use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::channel::oneshot;
use parking_lot::Mutex;
use windows::{
    Win32::{
        Foundation::{HMODULE, RECT, RPC_E_CHANGED_MODE, SIZE},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
                D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_11_1,
            },
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
                ID3D11Texture2D,
            },
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            Gdi::{
                BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
                GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
            },
        },
        Media::MediaFoundation::{
            CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEngine,
            IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify,
            IMFMediaEngineNotify_Impl, MF_ACCESSMODE_READ, MF_FILEFLAGS_NONE,
            MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT,
            MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
            MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_VERSION, MFARGB,
            MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateFile, MFSTARTUP_FULL,
            MFShutdown, MFStartup,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance,
            CoInitializeEx, CoUninitialize,
        },
        UI::Shell::{
            IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
            SIIGBF_THUMBNAILONLY,
        },
    },
    core::{BSTR, HSTRING, Interface as _},
};
use windows_core::implement;

/// How often the player thread asks the media engine for a new frame. The
/// engine only hands out frames in frame-server mode when it is asked.
const FRAME_POLL_INTERVAL: Duration = Duration::from_millis(4);
/// The smallest change of the playback position that is reported on its own,
/// when no new frame comes with it.
const POSITION_REPORT_STEP: f64 = 0.1;

pub(crate) struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct PlaybackState {
    pub loaded: bool,
    pub duration: Option<f64>,
    pub position: f64,
    pub paused: bool,
    pub ended: bool,
    pub muted: bool,
    pub volume: f64,
    pub has_video: bool,
    pub error: Option<String>,
    /// The newest frame the UI hasn't taken yet.
    pub frame: Option<VideoFrame>,
}

enum Command {
    Play,
    Pause,
    Seek(f64),
    SetVolume(f64),
    SetMuted(bool),
    SetOutputSize {
        width: u32,
        height: u32,
    },
    EngineEvent {
        event: u32,
        param1: usize,
        param2: u32,
    },
    Shutdown,
}

/// Plays a video file with the Media Foundation media engine on a thread of
/// its own. The engine plays the audio itself; video frames are copied into
/// [`PlaybackState::frame`] for the UI to draw.
pub(crate) struct VideoPlayback {
    commands: mpsc::Sender<Command>,
    state: Arc<Mutex<PlaybackState>>,
}

impl VideoPlayback {
    pub fn start(path: PathBuf, changed: async_channel::Sender<()>) -> Result<Self> {
        let (commands, command_receiver) = mpsc::channel();
        let state = Arc::new(Mutex::new(PlaybackState {
            paused: true,
            volume: 1.0,
            ..PlaybackState::default()
        }));
        thread::Builder::new()
            .name("media-viewer-video".into())
            .spawn({
                let state = state.clone();
                let event_sender = commands.clone();
                move || run_player(path, command_receiver, event_sender, state, changed)
            })
            .context("starting the video player thread")?;
        Ok(Self { commands, state })
    }

    pub fn state(&self) -> &Arc<Mutex<PlaybackState>> {
        &self.state
    }

    pub fn play(&self) {
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn seek(&self, seconds: f64) {
        self.send(Command::Seek(seconds));
    }

    pub fn set_volume(&self, volume: f64) {
        self.send(Command::SetVolume(volume));
    }

    pub fn set_muted(&self, muted: bool) {
        self.send(Command::SetMuted(muted));
    }

    /// Frames are scaled to this size in device pixels before they are copied
    /// out, so a 4K video shown in a small modal doesn't copy 4K frames.
    pub fn set_output_size(&self, width: u32, height: u32) {
        self.send(Command::SetOutputSize { width, height });
    }

    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            log::debug!("video player thread has already stopped");
        }
    }
}

impl Drop for VideoPlayback {
    fn drop(&mut self) {
        self.commands.send(Command::Shutdown).ok();
    }
}

struct ComApartment {
    initialized: bool,
}

impl ComApartment {
    fn enter(multithreaded: bool) -> Result<Self> {
        let model = if multithreaded {
            COINIT_MULTITHREADED
        } else {
            COINIT_APARTMENTTHREADED
        };
        let result = unsafe { CoInitializeEx(None, model) };
        if result == RPC_E_CHANGED_MODE {
            return Ok(Self { initialized: false });
        }
        result.ok().context("initializing COM")?;
        Ok(Self { initialized: true })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

struct MediaFoundation;

impl MediaFoundation {
    fn start() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.context("starting Media Foundation")?;
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        if let Err(error) = unsafe { MFShutdown() } {
            log::error!("failed to shut Media Foundation down: {error}");
        }
    }
}

fn run_player(
    path: PathBuf,
    commands: mpsc::Receiver<Command>,
    event_sender: mpsc::Sender<Command>,
    state: Arc<Mutex<PlaybackState>>,
    changed: async_channel::Sender<()>,
) {
    let result = (|| -> Result<()> {
        // The player is declared last so that it shuts the engine down before
        // Media Foundation and COM go away.
        let _apartment = ComApartment::enter(true)?;
        let _media_foundation = MediaFoundation::start()?;
        let mut player = Player::new(&path, event_sender)?;
        let result = player.run(&commands, &state, &changed);
        player.shutdown();
        result
    })();
    if let Err(error) = result {
        log::error!("video playback of {path:?} failed: {error:#}");
        state.lock().error = Some(format!("{error:#}"));
        changed.try_send(()).ok();
    }
}

#[implement(IMFMediaEngineNotify)]
struct EngineNotify {
    events: mpsc::Sender<Command>,
}

impl IMFMediaEngineNotify_Impl for EngineNotify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
        // The engine calls this from its own threads; the player thread handles it.
        self.events
            .send(Command::EngineEvent {
                event,
                param1,
                param2,
            })
            .ok();
        Ok(())
    }
}

struct FrameTarget {
    width: u32,
    height: u32,
    render: ID3D11Texture2D,
    staging: ID3D11Texture2D,
}

struct Player {
    engine: IMFMediaEngine,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _device_manager: IMFDXGIDeviceManager,
    target: Option<FrameTarget>,
    output_size: Option<(u32, u32)>,
    last_frame_time: Option<i64>,
    frame_outdated: bool,
    reported_position: f64,
    reported_undecodable: bool,
}

impl Player {
    fn new(path: &Path, events: mpsc::Sender<Command>) -> Result<Self> {
        let (device, context) = create_device()?;
        unsafe {
            // The engine decodes on its own threads with the same device.
            let multithread: ID3D11Multithread =
                context.cast().context("enabling multithreaded Direct3D")?;
            // Returns whether protection was on before, which doesn't matter here.
            let _was_protected = multithread.SetMultithreadProtected(true);

            let mut reset_token = 0;
            let mut device_manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut device_manager)
                .context("creating the DXGI device manager")?;
            let device_manager = device_manager.context("no DXGI device manager")?;
            device_manager
                .ResetDevice(&device, reset_token)
                .context("handing the device to Media Foundation")?;

            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let attributes = attributes.context("no media engine attributes")?;
            let notify: IMFMediaEngineNotify = EngineNotify { events }.into();
            attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &device_manager)?;
            attributes.SetUINT32(
                &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
            )?;

            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                    .context("creating the media engine factory")?;
            let engine = factory
                .CreateInstance(0, &attributes)
                .context("creating the media engine")?;

            let stream = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                &HSTRING::from(path),
            )
            .with_context(|| format!("opening {path:?}"))?;
            let engine_ex: IMFMediaEngineEx = engine.cast()?;
            engine.SetAutoPlay(true)?;
            // The URL only tells the engine the file type, from its extension.
            engine_ex
                .SetSourceFromByteStream(&stream, &BSTR::from(path.to_string_lossy().as_ref()))
                .context("loading the video")?;

            Ok(Self {
                engine,
                device,
                context,
                _device_manager: device_manager,
                target: None,
                output_size: None,
                last_frame_time: None,
                frame_outdated: false,
                reported_position: 0.0,
                reported_undecodable: false,
            })
        }
    }

    fn run(
        &mut self,
        commands: &mpsc::Receiver<Command>,
        state: &Mutex<PlaybackState>,
        changed: &async_channel::Sender<()>,
    ) -> Result<()> {
        loop {
            let first = match commands.recv_timeout(FRAME_POLL_INTERVAL) {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            };
            let mut state_changed = false;
            for command in first
                .into_iter()
                .chain(std::iter::from_fn(|| commands.try_recv().ok()))
            {
                if matches!(command, Command::Shutdown) {
                    return Ok(());
                }
                state_changed |= self.handle(command, state);
            }
            state_changed |= self.update_state(state);
            match self.copy_new_frame() {
                Ok(Some(frame)) => {
                    state.lock().frame = Some(frame);
                    state_changed = true;
                }
                Ok(None) => {}
                Err(error) => {
                    log::error!("failed to copy a video frame: {error:#}");
                    // Retry on the next frame rather than every few milliseconds.
                    self.frame_outdated = false;
                }
            }
            if state_changed {
                changed.try_send(()).ok();
            }
        }
    }

    fn handle(&mut self, command: Command, state: &Mutex<PlaybackState>) -> bool {
        let result = unsafe {
            match command {
                Command::Play => self.engine.Play(),
                Command::Pause => self.engine.Pause(),
                Command::Seek(seconds) => self.engine.SetCurrentTime(seconds),
                Command::SetVolume(volume) => self.engine.SetVolume(volume),
                Command::SetMuted(muted) => self.engine.SetMuted(muted),
                Command::SetOutputSize { width, height } => {
                    if self.output_size != Some((width, height)) {
                        self.output_size = Some((width, height));
                        self.frame_outdated = true;
                    }
                    Ok(())
                }
                Command::EngineEvent {
                    event,
                    param1,
                    param2,
                } => {
                    return self.handle_engine_event(event, param1, param2, state);
                }
                Command::Shutdown => Ok(()),
            }
        };
        if let Err(error) = result {
            log::error!("video player command failed: {error}");
        }
        true
    }

    fn handle_engine_event(
        &mut self,
        event: u32,
        param1: usize,
        param2: u32,
        state: &Mutex<PlaybackState>,
    ) -> bool {
        let event = MF_MEDIA_ENGINE_EVENT(event as i32);
        if event == MF_MEDIA_ENGINE_EVENT_ERROR {
            let reason = match param1 {
                1 => "playback was aborted",
                2 => "a network error occurred",
                3 => "the video could not be decoded",
                4 => "this video format is not supported",
                5 => "the video is encrypted",
                _ => "playback failed",
            };
            let detail = windows::core::Error::from_hresult(windows::core::HRESULT(param2 as i32));
            state.lock().error = Some(format!("{reason}: {} ({:#010x})", detail.message(), param2));
            true
        } else if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA {
            let has_video = unsafe { self.engine.HasVideo() }.as_bool();
            let mut state = state.lock();
            state.loaded = true;
            state.has_video = has_video;
            if !has_video {
                state.error = Some("This file has no video track.".into());
            }
            true
        } else {
            false
        }
    }

    fn update_state(&mut self, state: &Mutex<PlaybackState>) -> bool {
        let (duration, position, paused, ended, muted, volume) = unsafe {
            (
                self.engine.GetDuration(),
                self.engine.GetCurrentTime(),
                self.engine.IsPaused().as_bool(),
                self.engine.IsEnded().as_bool(),
                self.engine.GetMuted().as_bool(),
                self.engine.GetVolume(),
            )
        };
        let duration = (duration.is_finite() && duration > 0.0).then_some(duration);
        let mut state = state.lock();
        let position_moved = (position - self.reported_position).abs() >= POSITION_REPORT_STEP;
        let changed = position_moved
            || state.duration != duration
            || state.paused != paused
            || state.ended != ended
            || state.muted != muted
            || state.volume != volume;
        // Without a decoder the engine plays a video through without a single
        // frame and reports no error.
        if ended
            && self.last_frame_time.is_none()
            && !self.reported_undecodable
            && state.error.is_none()
            && unsafe { self.engine.HasVideo() }.as_bool()
        {
            self.reported_undecodable = true;
            state.error = Some(
                "Windows has no decoder for this video's format. Open it with another app.".into(),
            );
            return true;
        }
        if changed {
            self.reported_position = position;
            state.duration = duration;
            state.position = position;
            state.paused = paused;
            state.ended = ended;
            state.muted = muted;
            state.volume = volume;
        }
        changed
    }

    fn copy_new_frame(&mut self) -> Result<Option<VideoFrame>> {
        if !unsafe { self.engine.HasVideo() }.as_bool() {
            return Ok(None);
        }
        // The engine reports `S_FALSE` when there's no new frame, which the
        // bindings can't tell from `S_OK`, so frames are told apart by time.
        let Ok(frame_time) = (unsafe { self.engine.OnVideoStreamTick() }) else {
            return Ok(None);
        };
        // The engine reports this time while it has no decoded frame, which
        // is all it ever reports when Windows has no decoder for the video.
        if frame_time == i64::MIN {
            return Ok(None);
        }
        if self.last_frame_time == Some(frame_time) && !self.frame_outdated {
            return Ok(None);
        }
        let Some((width, height)) = self.frame_size() else {
            return Ok(None);
        };
        self.ensure_target(width, height)?;
        let target = self.target.as_ref().context("no video frame texture")?;
        let destination = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        let border = MFARGB {
            rgbBlue: 0,
            rgbGreen: 0,
            rgbRed: 0,
            rgbAlpha: 255,
        };
        let mut bgra = unsafe {
            self.engine
                .TransferVideoFrame(&target.render, None, &destination, Some(&border))
                .context("transferring the video frame")?;
            self.context.CopyResource(&target.staging, &target.render);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&target.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("reading the video frame")?;
            let row_length = width as usize * 4;
            let row_pitch = mapped.RowPitch as usize;
            let mut bgra = vec![0; row_length * height as usize];
            let source = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                row_pitch * (height as usize - 1) + row_length,
            );
            for (row_index, row) in bgra.chunks_exact_mut(row_length).enumerate() {
                let start = row_index * row_pitch;
                row.copy_from_slice(&source[start..start + row_length]);
            }
            self.context.Unmap(&target.staging, 0);
            bgra
        };
        // Video processors don't all write an opaque alpha channel.
        for pixel in bgra.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        self.last_frame_time = Some(frame_time);
        self.frame_outdated = false;
        Ok(Some(VideoFrame {
            width,
            height,
            bgra,
        }))
    }

    /// The size frames are copied at: the video's display size, scaled down to
    /// fit the area the UI shows it in.
    fn frame_size(&self) -> Option<(u32, u32)> {
        let (mut native_width, mut native_height) = (0, 0);
        unsafe {
            self.engine
                .GetNativeVideoSize(Some(&mut native_width), Some(&mut native_height))
                .ok()?;
        }
        if native_width == 0 || native_height == 0 {
            return None;
        }
        let (mut aspect_x, mut aspect_y) = (0, 0);
        let display_width = match unsafe {
            self.engine
                .GetVideoAspectRatio(Some(&mut aspect_x), Some(&mut aspect_y))
        } {
            Ok(()) if aspect_x > 0 && aspect_y > 0 => {
                (native_height as f64 * aspect_x as f64 / aspect_y as f64).round()
            }
            _ => native_width as f64,
        };
        let display_height = native_height as f64;
        let scale = match self.output_size {
            Some((width, height)) if width > 0 && height > 0 => (width as f64 / display_width)
                .min(height as f64 / display_height)
                .min(1.0),
            _ => 1.0,
        };
        Some((
            ((display_width * scale).round() as u32).max(2),
            ((display_height * scale).round() as u32).max(2),
        ))
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<()> {
        let reusable = self
            .target
            .as_ref()
            .is_some_and(|target| target.width == width && target.height == height);
        if !reusable {
            let mut description = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut render = None;
            unsafe {
                self.device
                    .CreateTexture2D(&description, None, Some(&mut render))
            }
            .context("creating the video frame texture")?;
            description.Usage = D3D11_USAGE_STAGING;
            description.BindFlags = 0;
            description.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            unsafe {
                self.device
                    .CreateTexture2D(&description, None, Some(&mut staging))
            }
            .context("creating the video frame staging texture")?;
            self.target = Some(FrameTarget {
                width,
                height,
                render: render.context("no video frame texture")?,
                staging: staging.context("no video frame staging texture")?,
            });
        }
        Ok(())
    }

    fn shutdown(&self) {
        if let Err(error) = unsafe { self.engine.Shutdown() } {
            log::error!("failed to shut the media engine down: {error}");
        }
    }
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut last_error = None;
    let driver_types: [D3D_DRIVER_TYPE; 2] = [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP];
    for driver_type in driver_types {
        let mut device = None;
        let mut context = None;
        let result = unsafe {
            D3D11CreateDevice(
                None,
                driver_type,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match (result, device, context) {
            (Ok(()), Some(device), Some(context)) => return Ok((device, context)),
            (Err(error), _, _) => last_error = Some(error),
            _ => {}
        }
    }
    Err(match last_error {
        Some(error) => anyhow!(error).context("creating a Direct3D device for video"),
        None => anyhow!("no Direct3D device for video"),
    })
}

/// The thumbnail Windows Explorer shows for a file, `size` pixels on its
/// longer side.
pub(crate) async fn video_thumbnail(path: PathBuf, size: u32) -> Result<VideoFrame> {
    let (sender, receiver) = oneshot::channel();
    // The shell's thumbnail providers expect a single-threaded apartment,
    // which the background executor's threads don't have.
    thread::Builder::new()
        .name("media-viewer-thumbnail".into())
        .spawn(move || {
            sender.send(shell_thumbnail(&path, size)).ok();
        })
        .context("starting the thumbnail thread")?;
    receiver.await.context("the thumbnail thread stopped")?
}

fn shell_thumbnail(path: &Path, size: u32) -> Result<VideoFrame> {
    let _apartment = ComApartment::enter(false)?;
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None)
                .with_context(|| format!("opening {path:?} in the shell"))?;
        let bitmap = factory
            .GetImage(
                SIZE {
                    cx: size as i32,
                    cy: size as i32,
                },
                SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY,
            )
            .with_context(|| format!("no thumbnail for {path:?}"))?;
        let result = bitmap_pixels(bitmap);
        if !DeleteObject(HGDIOBJ(bitmap.0)).as_bool() {
            log::error!("failed to delete a thumbnail bitmap");
        }
        result
    }
}

unsafe fn bitmap_pixels(bitmap: HBITMAP) -> Result<VideoFrame> {
    let mut info = BITMAP::default();
    let copied = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut info as *mut BITMAP as *mut c_void),
        )
    };
    if copied == 0 || info.bmWidth <= 0 || info.bmHeight == 0 {
        bail!("the thumbnail bitmap is empty");
    }
    let width = info.bmWidth as u32;
    let height = info.bmHeight.unsigned_abs();
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // A negative height asks for rows top to bottom.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let rows = unsafe {
        let device_context = GetDC(None);
        let rows = GetDIBits(
            device_context,
            bitmap,
            0,
            height,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut header,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, device_context);
        rows
    };
    if rows <= 0 {
        bail!("failed to read the thumbnail bitmap");
    }
    // Bitmaps without an alpha channel come back fully transparent.
    if bgra.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        for pixel in bgra.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Ok(VideoFrame {
        width,
        height,
        bgra,
    })
}
