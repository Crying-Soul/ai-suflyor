//! Audio capture for microphone and system audio sources.
//!
//! Every stream is captured at the device's native rate and channel count, then
//! downmixed and resampled (rubato) to 16 kHz mono f32, and delivered through a
//! lock-free ring buffer, so the capture thread never blocks on the consumer.

#[cfg(windows)]
use std::collections::VecDeque;
#[cfg(target_os = "macos")]
use std::ffi::CStr;
#[cfg(windows)]
use std::ffi::OsStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
#[cfg(windows)]
use tracing::warn;
use tracing::{debug, error, info};
#[cfg(windows)]
use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};

pub const SAMPLE_RATE: u32 = 16_000;
/// Ring buffer capacity: 10 s of audio. The consumer drains every ~20 ms.
const RING_CAPACITY: usize = SAMPLE_RATE as usize * 10;
/// Loopback delivers no packets while nothing plays; pad silence once the gap exceeds this.
#[cfg(windows)]
const GAP_FILL_THRESHOLD: usize = SAMPLE_RATE as usize / 10;
/// A longer gap is not silence but a stalled thread (sleep, hibernation): the capture restarts
/// on a fresh timeline instead of padding hours of zeros.
#[cfg(windows)]
const MAX_GAP: usize = SAMPLE_RATE as usize * 2;

#[derive(Debug, Clone)]
pub enum Source {
    /// Default capture device, or the first whose name contains the given substring.
    Mic { device: Option<String> },
    /// Everything played on the default render device.
    SystemLoopback,
    /// Audio of one process tree on Windows 10 2004+, e.g. "chrome.exe".
    Process { name: String },
}

impl Source {
    /// Parses "system", "process:chrome.exe".
    pub fn parse_them(s: &str) -> Source {
        match s.split_once(':') {
            Some(("process", name)) if !name.is_empty() => Source::Process { name: name.to_string() },
            _ => Source::SystemLoopback,
        }
    }
}

pub struct Capture {
    pub consumer: rtrb::Consumer<f32>,
    /// Human-readable description of what is being captured.
    pub description: String,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    /// Why the capture thread stopped, once it has.
    error: Arc<std::sync::Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// True once the capture thread has died (device removed, default device changed, etc.).
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    /// The reason the capture thread stopped, if it failed.
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Starts capturing on a dedicated thread. Returns once the stream is running
/// (or failed to start).
pub fn start(source: Source, name: &str) -> Result<Capture> {
    let (producer, consumer) = rtrb::RingBuffer::new(RING_CAPACITY);
    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    let error = Arc::new(std::sync::Mutex::new(None));
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<String>>(1);

    let thread = {
        let stop = stop.clone();
        let failed = failed.clone();
        let error = error.clone();
        let name = name.to_string();
        std::thread::Builder::new().name(format!("capture-{name}")).spawn(move || {
            if let Err(e) = capture_thread(&source, producer, &stop, &ready_tx) {
                error!("capture {name} stopped: {e:#}");
                *error.lock().unwrap() = Some(format!("{e:#}"));
                failed.store(true, Ordering::Relaxed);
                // If we failed before signalling readiness, report the error to start().
                let _ = ready_tx.try_send(Err(e));
            }
        })?
    };

    // macOS may show a first-use microphone permission prompt before CoreAudio
    // starts the stream. Keep the caller waiting long enough for that deliberate
    // user action instead of reporting a false startup failure after 10 seconds.
    let description = ready_rx.recv_timeout(Duration::from_secs(60)).map_err(|_| anyhow!("capture {name}: timed out starting"))??;
    info!("capture {name}: {description}");
    Ok(Capture { consumer, description, stop, failed, error, thread: Some(thread) })
}

#[cfg(windows)]
fn capture_thread(source: &Source, mut producer: rtrb::Producer<f32>, stop: &AtomicBool, ready: &std::sync::mpsc::SyncSender<Result<String>>) -> Result<()> {
    wasapi::initialize_mta().ok().context("CoInitializeEx")?;
    set_pro_audio_priority();

    let (mut client, description, fill_gaps) = open_client(source)?;
    let watch = Watch::start(source)?;
    // Capture at the engine's native rate/channel count. WASAPI autoconvert is only
    // used for the sample type: its resampler produces garbage for large ratios
    // (e.g. a 192 kHz Focusrite loopback down to 16 kHz). Downmix + resample here.
    let (rate, channels) = match source {
        // Process loopback clients have no mix format; the engine converts to what we ask.
        Source::Process { .. } => (48_000usize, 2usize),
        _ => {
            let mix = client.get_mixformat().context("get_mixformat")?;
            (mix.get_samplespersec() as usize, mix.get_nchannels() as usize)
        }
    };
    let format = WaveFormat::new(32, 32, SampleType::Float, rate, channels, None);
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
    client.initialize_client(&format, Direction::Capture, mode, None).context("initialize_client")?;
    let event = client.set_get_eventhandle().context("event handle")?;
    let capture = client.get_audiocaptureclient().context("capture client")?;
    let mut resampler = Downsampler::new(rate)?;
    client.start_stream().context("start_stream")?;
    let _ = ready.try_send(Ok(format!("{description} [{rate} Hz, {channels} ch]")));

    let frame_bytes = 4 * channels;
    let mut bytes: VecDeque<u8> = VecDeque::with_capacity(rate * frame_bytes);
    let mut mono: Vec<f32> = Vec::with_capacity(rate);
    let mut out: Vec<f32> = Vec::with_capacity(SAMPLE_RATE as usize);
    let started = Instant::now();
    let mut emitted: usize = 0;
    let mut dropped: usize = 0;
    let mut last_packet = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        // Wake at least every 20 ms so gap filling and stop checks stay timely.
        let _ = event.wait_for_event(20);
        if let Some(why) = watch.changed() {
            bail!("{why}");
        }

        loop {
            let frames = match capture.get_next_packet_size()? {
                Some(n) if n > 0 => n as usize,
                _ => break,
            };
            last_packet = Instant::now();
            let before = bytes.len();
            let info = capture.read_from_device_to_deque(&mut bytes)?;
            if info.flags.silent {
                // The buffer content is undefined for silent packets.
                for b in bytes.range_mut(before..) {
                    *b = 0;
                }
            }
            if info.flags.data_discontinuity {
                debug!("data discontinuity ({frames} frames)");
            }
        }

        // Interleaved f32 frames -> mono (channel average).
        let n_frames = bytes.len() / frame_bytes;
        if n_frames > 0 {
            let (a, b) = bytes.as_slices();
            let mut iter = a.iter().chain(b.iter()).copied();
            let scale = 1.0 / channels as f32;
            for _ in 0..n_frames {
                let mut acc = 0.0f32;
                for _ in 0..channels {
                    let v = [iter.next().unwrap(), iter.next().unwrap(), iter.next().unwrap(), iter.next().unwrap()];
                    acc += f32::from_le_bytes(v);
                }
                mono.push(acc * scale);
            }
            bytes.drain(..n_frames * frame_bytes);
        }

        out.clear();
        resampler.process(&mut mono, &mut out)?;
        for &s in &out {
            if producer.push(s).is_err() {
                dropped += 1;
            }
        }
        emitted += out.len();

        // Keep the loopback timeline aligned with wall clock while nothing is playing. Only while no
        // packets come: a device clock a little slower than the wall clock would otherwise get
        // silence inserted into continuous speech.
        if fill_gaps && last_packet.elapsed().as_millis() > 100 {
            let expected = (started.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as usize;
            if expected > emitted + MAX_GAP {
                bail!("capture stalled for {} s (sleep?), restarting", (expected - emitted) / SAMPLE_RATE as usize);
            }
            if expected > emitted + GAP_FILL_THRESHOLD {
                let pad = expected - emitted - GAP_FILL_THRESHOLD / 2;
                for _ in 0..pad {
                    if producer.push(0.0).is_err() {
                        dropped += 1;
                    }
                }
                emitted += pad;
            }
        }

        if dropped > 0 {
            warn!("ring buffer full, dropped {dropped} samples (consumer too slow)");
            dropped = 0;
        }
    }
    client.stop_stream()?;
    Ok(())
}

/// macOS does not offer WASAPI-style loopback on an ordinary output device.
/// System capture therefore uses a loopback input exposed by BlackHole, Loopback,
/// Soundflower, or another CoreAudio virtual device. The user configures that
/// device as the system-output route in Audio MIDI Setup.
#[cfg(target_os = "macos")]
fn capture_thread(source: &Source, producer: rtrb::Producer<f32>, stop: &AtomicBool, ready: &std::sync::mpsc::SyncSender<Result<String>>) -> Result<()> {
    use cpal::traits::{DeviceTrait, StreamTrait};

    if matches!(source, Source::SystemLoopback) {
        return capture_macos_system_loopback(producer, stop, ready);
    }
    let host = cpal::default_host();
    let (device, description) = open_macos_input(&host, source)?;
    let config = device.default_input_config().context("read input configuration")?;
    let channels = usize::from(config.channels());
    if channels == 0 {
        bail!("selected audio input has no channels");
    }
    let rate = config.sample_rate().0 as usize;
    let stream_error = Arc::new(std::sync::Mutex::new(None));
    let stream = build_macos_stream(&device, &config, producer, channels, rate, &stream_error)?;
    stream.play().context("start input stream")?;
    let _ = ready.try_send(Ok(format!("{description} [{rate} Hz, {channels} ch]")));

    while !stop.load(Ordering::Relaxed) && stream_error.lock().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
    let capture_error = stream_error.lock().unwrap().clone();
    if let Some(error) = capture_error {
        bail!("{error}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_macos_input(host: &cpal::Host, source: &Source) -> Result<(cpal::Device, String)> {
    use cpal::traits::{DeviceTrait, HostTrait};

    match source {
        Source::Mic { device } => {
            let dev = match device.as_deref().filter(|name| !name.is_empty()) {
                None => host.default_input_device().ok_or_else(|| anyhow!("no default microphone input device"))?,
                Some(want) => find_macos_input(host, want)?,
            };
            let name = dev.name().context("read microphone name")?;
            Ok((dev, format!("mic: {name}")))
        }
        Source::SystemLoopback => unreachable!("system loopback is handled before opening an input device"),
        Source::Process { .. } => bail!("per-process audio capture is currently available only on Windows; use system capture on macOS"),
    }
}

#[cfg(target_os = "macos")]
fn find_macos_input(host: &cpal::Host, want: &str) -> Result<cpal::Device> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let want = want.to_lowercase();
    host.input_devices()
        .context("enumerate input devices")?
        .find(|device| device.name().is_ok_and(|name| name.to_lowercase().contains(&want)))
        .ok_or_else(|| anyhow!("no input device matching {want:?}"))
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct NativeLoopback {
    _private: [u8; 0],
}

#[cfg(target_os = "macos")]
type NativeLoopbackCallback = unsafe extern "C" fn(*const *const f32, u32, u32, u32, f64, *mut std::ffi::c_void);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn suflyor_loopback_create(
        loopback: *mut *mut NativeLoopback,
        sample_rate: *mut f64,
        channels: *mut u32,
        error: *mut std::ffi::c_char,
        error_length: usize,
    ) -> i32;
    fn suflyor_loopback_start(
        loopback: *mut NativeLoopback,
        callback: NativeLoopbackCallback,
        context: *mut std::ffi::c_void,
        error: *mut std::ffi::c_char,
        error_length: usize,
    ) -> i32;
    fn suflyor_loopback_destroy(loopback: *mut NativeLoopback);
}

#[cfg(target_os = "macos")]
struct MacLoopbackSink {
    producer: rtrb::Producer<f32>,
    resampler: Downsampler,
    mono: Vec<f32>,
    output: Vec<f32>,
    error: Arc<std::sync::Mutex<Option<String>>>,
}

#[cfg(target_os = "macos")]
impl MacLoopbackSink {
    fn push(&mut self, buffers: *const *const f32, buffer_count: u32, frames: u32, channels_per_buffer: u32) -> Result<()> {
        if buffers.is_null() || buffer_count == 0 || channels_per_buffer == 0 {
            bail!("Core Audio tap delivered an invalid audio buffer");
        }
        let samples_per_buffer = frames as usize * channels_per_buffer as usize;
        for index in 0..buffer_count as usize {
            if unsafe { *buffers.add(index) }.is_null() {
                bail!("Core Audio tap delivered an invalid audio buffer");
            }
        }
        let total_channels = buffer_count as usize * channels_per_buffer as usize;
        for frame in 0..frames as usize {
            let mut sum = 0.0;
            for index in 0..buffer_count as usize {
                let buffer = unsafe { std::slice::from_raw_parts(*buffers.add(index), samples_per_buffer) };
                let offset = frame * channels_per_buffer as usize;
                sum += buffer[offset..offset + channels_per_buffer as usize].iter().sum::<f32>();
            }
            self.mono.push(sum / total_channels as f32);
        }
        self.output.clear();
        self.resampler.process(&mut self.mono, &mut self.output)?;
        for &sample in &self.output {
            if self.producer.push(sample).is_err() {
                debug!("macOS audio ring buffer full, dropping samples");
                break;
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn receive_macos_loopback(
    buffers: *const *const f32,
    buffer_count: u32,
    frames: u32,
    channels_per_buffer: u32,
    _sample_rate: f64,
    context: *mut std::ffi::c_void,
) {
    let sink = unsafe { &mut *context.cast::<MacLoopbackSink>() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.push(buffers, buffer_count, frames, channels_per_buffer)));
    let message = match result {
        Ok(Err(error)) => Some(format!("system audio processing failed: {error:#}")),
        Err(_) => Some("system audio processing panicked".to_string()),
        Ok(Ok(())) => None,
    };
    if let Some(message) = message {
        *sink.error.lock().unwrap() = Some(message);
    }
}

#[cfg(target_os = "macos")]
fn capture_macos_system_loopback(producer: rtrb::Producer<f32>, stop: &AtomicBool, ready: &std::sync::mpsc::SyncSender<Result<String>>) -> Result<()> {
    let mut loopback = std::ptr::null_mut();
    let mut rate = 0.0;
    let mut channels = 0;
    let mut error = [0_i8; 512];
    let status = unsafe { suflyor_loopback_create(&mut loopback, &mut rate, &mut channels, error.as_mut_ptr(), error.len()) };
    if status != 0 {
        bail!("{}", native_loopback_error(&error));
    }
    let processing_error = Arc::new(std::sync::Mutex::new(None));
    let resampler = match Downsampler::new(rate as usize) {
        Ok(resampler) => resampler,
        Err(error) => {
            unsafe { suflyor_loopback_destroy(loopback) };
            return Err(error);
        }
    };
    let sink = Box::new(MacLoopbackSink {
        producer,
        resampler,
        mono: Vec::with_capacity(rate as usize),
        output: Vec::with_capacity(SAMPLE_RATE as usize),
        error: processing_error.clone(),
    });
    let sink = Box::into_raw(sink);
    let status = unsafe { suflyor_loopback_start(loopback, receive_macos_loopback, sink.cast(), error.as_mut_ptr(), error.len()) };
    if status != 0 {
        unsafe {
            drop(Box::from_raw(sink));
            suflyor_loopback_destroy(loopback);
        }
        bail!("{}", native_loopback_error(&error));
    }
    let _ = ready.try_send(Ok(format!("system loopback [{rate:.0} Hz, {channels} ch]")));
    while !stop.load(Ordering::Relaxed) && processing_error.lock().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe {
        suflyor_loopback_destroy(loopback);
    }
    let sink = unsafe { Box::from_raw(sink) };
    let capture_error = sink.error.lock().unwrap().clone();
    if let Some(error) = capture_error {
        bail!("{error}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn native_loopback_error(error: &[std::ffi::c_char]) -> String {
    unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy().into_owned()
}

#[cfg(target_os = "macos")]
fn build_macos_stream(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    producer: rtrb::Producer<f32>,
    channels: usize,
    rate: usize,
    stream_error: &Arc<std::sync::Mutex<Option<String>>>,
) -> Result<cpal::Stream> {
    use cpal::traits::DeviceTrait;

    let stream_config: cpal::StreamConfig = config.clone().into();
    macro_rules! build {
        ($sample:ty) => {{
            let mut producer = producer;
            let mut resampler = Downsampler::new(rate)?;
            let mut mono = Vec::with_capacity(rate);
            let mut out = Vec::with_capacity(SAMPLE_RATE as usize);
            let stream_error = Arc::clone(stream_error);
            device
                .build_input_stream(
                    &stream_config,
                    move |data: &[$sample], _| push_macos_samples(data, channels, &mut producer, &mut resampler, &mut mono, &mut out),
                    move |error| {
                        error!("macOS audio stream error: {error}");
                        *stream_error.lock().unwrap() = Some(format!("microphone stream failed: {error}"));
                    },
                    None,
                )
                .context("create input stream")
        }};
    }
    match config.sample_format() {
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::U16 => build!(u16),
        format => bail!("unsupported macOS input sample format: {format:?}"),
    }
}

#[cfg(target_os = "macos")]
fn push_macos_samples<T>(data: &[T], channels: usize, producer: &mut rtrb::Producer<f32>, resampler: &mut Downsampler, mono: &mut Vec<f32>, out: &mut Vec<f32>)
where
    T: cpal::Sample,
    f32: cpal::FromSample<T>,
{
    for frame in data.chunks_exact(channels) {
        let sum: f32 = frame.iter().map(|sample| sample.to_sample::<f32>()).sum();
        mono.push(sum / channels as f32);
    }
    out.clear();
    if let Err(error) = resampler.process(mono, out) {
        error!("macOS input resampling failed: {error:#}");
        return;
    }
    for &sample in out.iter() {
        if producer.push(sample).is_err() {
            debug!("macOS audio ring buffer full, dropping samples");
            break;
        }
    }
}

/// Mono downsampler to 16 kHz (FFT-based, fixed input chunks of ~20 ms).
enum Downsampler {
    Passthrough,
    Fft { r: Box<rubato::Fft<f32>>, buf: Vec<f32> },
}

impl Downsampler {
    fn new(rate: usize) -> Result<Downsampler> {
        if rate == SAMPLE_RATE as usize {
            return Ok(Downsampler::Passthrough);
        }
        let chunk = rate / 50;
        let r =
            rubato::Fft::<f32>::new(rate, SAMPLE_RATE as usize, chunk, 1, rubato::FixedSync::Input).map_err(|e| anyhow!("resampler {rate} -> 16000: {e}"))?;
        let buf = vec![0.0; rubato::Resampler::output_frames_max(&r)];
        Ok(Downsampler::Fft { r: Box::new(r), buf })
    }

    /// Consumes whole chunks from `input` (leaves the remainder) and appends output.
    fn process(&mut self, input: &mut Vec<f32>, output: &mut Vec<f32>) -> Result<()> {
        use rubato::Resampler;
        use rubato::audioadapter_buffers::direct::InterleavedSlice;
        match self {
            Downsampler::Passthrough => {
                output.extend_from_slice(input);
                input.clear();
            }
            Downsampler::Fft { r, buf } => {
                let mut off = 0;
                loop {
                    let need = r.input_frames_next();
                    if input.len() - off < need {
                        break;
                    }
                    let inp = InterleavedSlice::new(&input[off..off + need], 1, need).map_err(|e| anyhow!("{e}"))?;
                    let cap = buf.len();
                    let mut outp = InterleavedSlice::new_mut(&mut buf[..], 1, cap).map_err(|e| anyhow!("{e}"))?;
                    let (_, produced) = r.process_into_buffer(&inp, &mut outp, None).map_err(|e| anyhow!("resample: {e}"))?;
                    output.extend_from_slice(&buf[..produced]);
                    off += need;
                }
                input.drain(..off);
            }
        }
        Ok(())
    }
}

/// What makes a running capture stale: a new default device, or the captured process exiting.
#[cfg(windows)]
enum Watch {
    None,
    /// Set by the device notification callback when the default device of the watched direction changes.
    Default {
        changed: Arc<AtomicBool>,
        _reg: wasapi::DeviceEventRegistration,
    },
    Process {
        handle: windows::Win32::Foundation::HANDLE,
        name: String,
    },
}

#[cfg(windows)]
impl Watch {
    fn start(source: &Source) -> Result<Watch> {
        let direction = match source {
            Source::Mic { device } if device.as_deref().is_none_or(str::is_empty) => Direction::Capture,
            Source::SystemLoopback => Direction::Render,
            Source::Process { name } => {
                use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
                let pid = find_root_process(name)?;
                // SAFETY: plain Win32 call; the handle is closed in Drop.
                let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.context("OpenProcess")?;
                return Ok(Watch::Process { handle, name: name.clone() });
            }
            Source::Mic { .. } => return Ok(Watch::None),
        };
        let changed = Arc::new(AtomicBool::new(false));
        let mut callbacks = wasapi::DeviceEventCallbacks::new();
        let flag = changed.clone();
        // get_default_device uses the Console role: only its changes matter.
        callbacks.set_default_device_callback(move |dir, role, _| {
            if dir == direction && role == wasapi::Role::Console {
                flag.store(true, Ordering::Relaxed);
            }
        });
        let reg = wasapi::DeviceEnumerator::new()?.register_notification_callback(callbacks)?;
        Ok(Watch::Default { changed, _reg: reg })
    }

    /// Why the capture must restart, once it must.
    fn changed(&self) -> Option<String> {
        match self {
            Watch::None => None,
            Watch::Default { changed, .. } => changed.load(Ordering::Relaxed).then(|| "default audio device changed".to_string()),
            Watch::Process { handle, name } => {
                use windows::Win32::Foundation::WAIT_OBJECT_0;
                use windows::Win32::System::Threading::WaitForSingleObject;
                // SAFETY: the handle is valid until Drop.
                (unsafe { WaitForSingleObject(*handle, 0) } == WAIT_OBJECT_0).then(|| format!("process {name} exited"))
            }
        }
    }
}

#[cfg(windows)]
impl Drop for Watch {
    fn drop(&mut self) {
        if let Watch::Process { handle, .. } = self {
            // SAFETY: opened by OpenProcess in `start`, closed once.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(*handle) };
        }
    }
}

/// Returns (client, description, needs gap filling).
#[cfg(windows)]
fn open_client(source: &Source) -> Result<(AudioClient, String, bool)> {
    let enumerator = wasapi::DeviceEnumerator::new()?;
    match source {
        Source::Mic { device } => {
            let dev = match device.as_deref().filter(|d| !d.is_empty()) {
                None => enumerator.get_default_device(Direction::Capture)?,
                Some(want) => {
                    let coll = enumerator.get_device_collection(Direction::Capture)?;
                    let want_lc = want.to_lowercase();
                    let mut found = None;
                    for i in 0..coll.get_nbr_devices()? {
                        let d = coll.get_device_at_index(i)?;
                        if d.get_friendlyname()?.to_lowercase().contains(&want_lc) {
                            found = Some(d);
                            break;
                        }
                    }
                    found.ok_or_else(|| anyhow!("no capture device matching {want:?}"))?
                }
            };
            let name = dev.get_friendlyname()?;
            Ok((dev.get_iaudioclient()?, format!("mic: {name}"), false))
        }
        Source::SystemLoopback => {
            let dev = enumerator.get_default_device(Direction::Render)?;
            let name = dev.get_friendlyname()?;
            Ok((dev.get_iaudioclient()?, format!("system loopback: {name}"), true))
        }
        Source::Process { name } => {
            let pid = find_root_process(name)?;
            let client = AudioClient::new_application_loopback_client(pid, true)?;
            Ok((client, format!("process loopback: {name} (pid {pid})"), true))
        }
    }
}

/// Finds the root of a process tree by executable name (e.g. the browser process,
/// not its renderer/audio children), so include_tree captures all of it.
#[cfg(windows)]
fn find_root_process(name: &str) -> Result<u32> {
    use sysinfo::{ProcessRefreshKind, RefreshKind, System};
    let sys = System::new_with_specifics(RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing())).context("sysinfo")?;
    let target = OsStr::new(name);
    let procs: Vec<_> = sys.processes_by_exact_name(target).collect();
    if procs.is_empty() {
        bail!("process {name} is not running");
    }
    let root = procs.iter().find(|p| p.parent().and_then(|pp| sys.process(pp)).is_none_or(|pp| pp.name() != target)).unwrap_or(&procs[0]);
    Ok(root.pid().as_u32())
}

/// Registers the thread with MMCSS "Pro Audio" so capture is not starved under load.
#[cfg(windows)]
fn set_pro_audio_priority() {
    use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
    use windows::core::w;
    let mut task_index = 0u32;
    // SAFETY: valid null-terminated wide string and out pointer.
    if let Err(e) = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index) } {
        warn!("MMCSS registration failed: {e}");
    }
}

/// Executable names of the apps with an audio session on the default render device (for the
/// «Одно приложение» picker), sorted, without duplicates and without the system sounds session.
#[cfg(windows)]
pub fn list_audio_apps() -> Result<Vec<String>> {
    use sysinfo::{Pid, ProcessRefreshKind, RefreshKind, System};
    wasapi::initialize_mta().ok()?;
    let dev = wasapi::DeviceEnumerator::new()?.get_default_device(Direction::Render)?;
    let sessions = dev.get_iaudiosessionmanager()?.get_audiosessionenumerator()?;
    let sys = System::new_with_specifics(RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing())).context("sysinfo")?;
    let mut names: Vec<String> = (0..sessions.get_count()?)
        .filter_map(|i| sessions.get_session(i).ok()?.get_process_id().ok())
        .filter(|&pid| pid != 0 && pid != std::process::id()) // 0 = system sounds
        .filter_map(|pid| sys.process(Pid::from_u32(pid)).map(|p| p.name().to_string_lossy().into_owned()))
        .filter(|n| !n.eq_ignore_ascii_case("suflyor-core.exe"))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    Ok(names)
}

/// Lists capture device names (for config help).
#[cfg(windows)]
pub fn list_mics() -> Result<Vec<String>> {
    wasapi::initialize_mta().ok()?;
    let enumerator = wasapi::DeviceEnumerator::new()?;
    let coll = enumerator.get_device_collection(Direction::Capture)?;
    (0..coll.get_nbr_devices()?).map(|i| Ok(coll.get_device_at_index(i)?.get_friendlyname()?)).collect()
}

/// macOS does not expose a stable public list of applications producing audio.
#[cfg(target_os = "macos")]
pub fn list_audio_apps() -> Result<Vec<String>> {
    Ok(Vec::new())
}

/// Lists CoreAudio input devices, including installed loopback devices.
#[cfg(target_os = "macos")]
pub fn list_mics() -> Result<Vec<String>> {
    use cpal::traits::{DeviceTrait, HostTrait};
    cpal::default_host().input_devices().context("enumerate input devices")?.map(|device| device.name().context("read input device name")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `secs` of a 440 Hz tone at `rate` in uneven chunks; returns the 16 kHz output.
    fn run(rate: usize, secs: usize) -> Vec<f32> {
        let mut d = Downsampler::new(rate).unwrap();
        let tone: Vec<f32> = (0..rate * secs).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5).collect();
        let (mut input, mut out) = (Vec::new(), Vec::new());
        for chunk in tone.chunks(rate / 97 + 1) {
            input.extend_from_slice(chunk);
            d.process(&mut input, &mut out).unwrap();
            assert!(input.len() < rate / 50 + 1, "only a partial chunk is left over");
        }
        out
    }

    #[test]
    fn downsampler_keeps_time_and_level() {
        for rate in [16_000, 44_100, 48_000, 192_000] {
            let out = run(rate, 2);
            let want = 2 * SAMPLE_RATE as usize;
            // The FFT resampler holds back up to a chunk (20 ms = 320 samples) of delay.
            assert!(out.len() <= want && out.len() + 640 >= want, "{rate} Hz: {} samples", out.len());
            let tail = &out[out.len() / 2..];
            let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
            assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.02, "{rate} Hz: rms {rms}");
        }
    }

    #[cfg(target_os = "macos")]
    fn push_loopback(buffers: &[*const f32], frames: u32, channels_per_buffer: u32) -> Vec<f32> {
        let (producer, mut consumer) = rtrb::RingBuffer::new(64);
        let mut sink = MacLoopbackSink {
            producer,
            resampler: Downsampler::new(SAMPLE_RATE as usize).unwrap(),
            mono: Vec::new(),
            output: Vec::new(),
            error: Arc::new(std::sync::Mutex::new(None)),
        };
        sink.push(buffers.as_ptr(), buffers.len() as u32, frames, channels_per_buffer).unwrap();
        let mut output = Vec::new();
        while let Ok(sample) = consumer.pop() {
            output.push(sample);
        }
        output
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_loopback_downmixes_interleaved_and_planar_pcm_equally() {
        let interleaved = [0.2_f32, 0.6, -0.4, 0.4];
        let interleaved_output = push_loopback(&[interleaved.as_ptr()], 2, 2);
        assert_eq!(interleaved_output, [0.4, 0.0]);

        let left = [0.2_f32, -0.4];
        let right = [0.6_f32, 0.4];
        let planar_output = push_loopback(&[left.as_ptr(), right.as_ptr()], 2, 1);
        assert_eq!(planar_output, interleaved_output);
    }
}
