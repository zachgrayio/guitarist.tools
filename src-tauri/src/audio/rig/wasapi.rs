//! Native Windows low-latency WASAPI backend for the desktop live rig.
//!
//! Uses WASAPI Exclusive event-driven mode when a driver locks shared mode to ≥10 ms while
//! supporting a tighter hardware period, or `IAudioClient3::InitializeSharedAudioStream` when
//! low-latency shared mode is available, falling back cleanly to standard shared mode.

use std::ptr;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, bounded};
use windows::Win32::Devices::Properties::DEVPKEY_Device_FriendlyName;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_EVENT, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_ENGINE_PERIODICITY_LOCKED, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE, EDataFlow, IAudioCaptureClient,
    IAudioClient, IAudioClient3, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    WAVEFORMATEXTENSIBLE_0, eCapture, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentThread,
    INFINITE, SetEvent, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL, WaitForMultipleObjectsEx,
};
use windows::core::{Interface, PCWSTR};

use super::chain::{MAX_BLOCK, RigChain};
use super::engine::{Garbage, LiveRigStartConfig, LiveRigStatus, Meters, OutputState, RigCommand};
use super::ring::{DriftPolicy, SampleRing};
use crate::audio::devices::is_guitar_interface_or_modeler;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WasapiFormat {
    F32,
    I32,
    I24,
    I16,
}

#[derive(Debug, Clone, Copy)]
struct StreamFormatInfo {
    format: WasapiFormat,
    channels: u16,
    sample_rate: u32,
    bytes_per_frame: u16,
}

/// Snaps a requested buffer size to a valid `IAudioClient3` shared-mode period.
pub fn snap_shared_period(
    requested: u32,
    default_period: u32,
    fundamental: u32,
    min_period: u32,
    max_period: u32,
) -> u32 {
    if min_period == 0 || max_period < min_period {
        return default_period.max(16);
    }
    let step = fundamental.max(1);
    let clamped = requested.clamp(min_period, max_period);
    let rem = clamped % step;
    let rounded_up = if rem == 0 {
        clamped
    } else {
        clamped.saturating_add(step - rem)
    };
    if rounded_up <= max_period {
        return rounded_up.max(min_period);
    }
    let rounded_down = clamped - rem;
    if rounded_down >= min_period {
        rounded_down
    } else {
        min_period
    }
}

/// Keeps COM initialized in MTA for the lifetime of the guard when this call initialized it.
pub(super) struct ComGuard(bool);

impl ComGuard {
    pub(super) fn init_mta() -> Result<Self, String> {
        // SAFETY: Standard thread-local COM MTA initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!("COM initialization failed: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct ProAudioGuard(Option<HANDLE>);

impl ProAudioGuard {
    fn enter() -> Self {
        const TASK_NAME: [u16; 10] = [
            b'P' as u16,
            b'r' as u16,
            b'o' as u16,
            b' ' as u16,
            b'A' as u16,
            b'u' as u16,
            b'd' as u16,
            b'i' as u16,
            b'o' as u16,
            0,
        ];
        let mut task_index = 0u32;
        // SAFETY: `TASK_NAME` is NUL-terminated UTF-16 and `task_index` is a valid out-pointer.
        let handle = unsafe {
            AvSetMmThreadCharacteristicsW(PCWSTR(TASK_NAME.as_ptr()), &raw mut task_index).ok()
        };
        if handle.is_none() {
            // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle for the calling thread.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            }
        }
        Self(handle)
    }
}

impl Drop for ProAudioGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            // SAFETY: Reverts the MMCSS registration handle returned by `AvSetMmThreadCharacteristicsW`.
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

struct WaveFormatPtr(*mut WAVEFORMATEX);

impl Drop for WaveFormatPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by COM (`GetMixFormat` / `GetCurrentSharedModeEnginePeriod`).
            unsafe {
                CoTaskMemFree(Some(self.0.cast()));
            }
        }
    }
}

struct SendHandle(HANDLE);
// SAFETY: Win32 event `HANDLE`s are kernel objects safe to signal/wait across threads.
unsafe impl Send for SendHandle {}

struct SendClient<T>(T);
#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "WASAPI COM clients are created and used exclusively in the process-wide MTA"
)]
// SAFETY: WASAPI COM clients are created and used exclusively in the process-wide MTA.
unsafe impl<T> Send for SendClient<T> {}

pub struct WasapiStreams {
    in_stop: SendHandle,
    out_stop: SendHandle,
    in_thread: Option<JoinHandle<()>>,
    out_thread: Option<JoinHandle<()>>,
}

impl Drop for WasapiStreams {
    fn drop(&mut self) {
        // SAFETY: Both event handles remain open until after both threads have joined.
        unsafe {
            let _ = SetEvent(self.in_stop.0);
            let _ = SetEvent(self.out_stop.0);
        }
        if let Some(t) = self.in_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.out_thread.take() {
            let _ = t.join();
        }
        // SAFETY: Both worker threads have exited; closing the stop event handles is now safe.
        unsafe {
            let _ = CloseHandle(self.in_stop.0);
            let _ = CloseHandle(self.out_stop.0);
        }
    }
}

struct PreparedClient {
    audio_client: IAudioClient,
    event: HANDLE,
    format: StreamFormatInfo,
    period_frames: u32,
    buffer_frames: u32,
    stream_latency_ms: f64,
    is_exclusive: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "Orchestrates paired WASAPI capture/render setup, priming, and thread handoff"
)]
pub(super) fn open_wasapi_rig_streams(
    cfg: &LiveRigStartConfig,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
) -> Result<(WasapiStreams, LiveRigStatus, Sender<RigCommand>), String> {
    // SAFETY: COM MTA is initialized on `owner_loop`.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("Could not initialize Windows audio device enumerator: {e}"))?;

    let (in_dev, in_name) = select_endpoint(&enumerator, eCapture, cfg.input_device.as_deref())
        .ok_or_else(|| "No WASAPI audio input found.".to_string())?;
    let (out_dev, out_name) = select_endpoint(&enumerator, eRender, cfg.output_device.as_deref())
        .ok_or_else(|| "No WASAPI audio output found.".to_string())?;

    let in_prepared = prepare_client(&in_dev, cfg.buffer_frames, "input")?;
    let out_prepared = prepare_client(&out_dev, cfg.buffer_frames, "output")?;

    let sr = in_prepared.format.sample_rate;
    if out_prepared.format.sample_rate != sr {
        // SAFETY: Closing handles before returning early without starting threads.
        unsafe {
            let _ = CloseHandle(in_prepared.event);
            let _ = CloseHandle(out_prepared.event);
        }
        return Err(format!(
            "{in_name} runs at {:.1} kHz but {out_name} runs at {:.1} kHz. Set both to the same sample rate \
             (Windows Sound Settings → More sound settings → Advanced), or use the same device for input and output.",
            f64::from(sr) / 1000.0,
            f64::from(out_prepared.format.sample_rate) / 1000.0
        ));
    }

    // SAFETY: Both `IAudioClient`s are initialized for capture and render respectively.
    let capture_client: IAudioCaptureClient = unsafe { in_prepared.audio_client.GetService() }
        .map_err(|e| format!("Could not acquire WASAPI capture service for {in_name}: {e}"))?;
    // SAFETY: Output client is initialized for rendering.
    let render_client: IAudioRenderClient = unsafe { out_prepared.audio_client.GetService() }
        .map_err(|e| format!("Could not acquire WASAPI render service for {out_name}: {e}"))?;

    // Prime the render buffer with silence before starting so event-driven callbacks fire on steady
    // period boundaries instead of requesting the full double buffer on the very first wake.
    // SAFETY: `GetBuffer` returns `buffer_frames * bytes_per_frame` writable bytes; released immediately.
    unsafe {
        if let Ok(buf) = render_client.GetBuffer(out_prepared.buffer_frames) {
            let bytes =
                out_prepared.buffer_frames as usize * out_prepared.format.bytes_per_frame as usize;
            ptr::write_bytes(buf, 0, bytes);
            let _ = render_client.ReleaseBuffer(
                out_prepared.buffer_frames,
                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32,
            );
        }
    }

    let period_frames = in_prepared
        .period_frames
        .max(out_prepared.period_frames)
        .max(16);
    let policy = DriftPolicy::for_buffer(period_frames as usize);
    let ring = SampleRing::new((policy.ceiling * 4).max(8192));

    meters.underruns.store(0, Ordering::Relaxed);
    meters.buffer_frames.store(period_frames, Ordering::Relaxed);
    meters
        .observed_in_frames
        .store(in_prepared.period_frames, Ordering::Relaxed);
    meters
        .cushion_frames
        .store(policy.target as u32, Ordering::Relaxed);
    meters.input_peak_bits.store(0, Ordering::Relaxed);
    meters.output_open.store(false, Ordering::Relaxed);
    meters.input_gate_clamping.store(false, Ordering::Relaxed);
    meters.model_loaded.store(false, Ordering::Relaxed);
    meters
        .input_channel
        .store(cfg.input_channel, Ordering::Relaxed);
    meters.output_pair.store(cfg.output_pair, Ordering::Relaxed);

    let (rig_tx, rig_rx) = bounded::<RigCommand>(32);

    // SAFETY: Creates unnamed manual-reset Win32 events for clean thread shutdown.
    let in_stop = unsafe { CreateEventW(None, true, false, None) }
        .map_err(|e| format!("Could not create WASAPI input stop event: {e}"))?;
    // SAFETY: Creates unnamed manual-reset Win32 event.
    let out_stop = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| {
        // SAFETY: `in_stop` was just created above.
        unsafe {
            let _ = CloseHandle(in_stop);
        }
        format!("Could not create WASAPI output stop event: {e}")
    })?;

    let in_period_ms = f64::from(in_prepared.period_frames) / f64::from(sr) * 1000.0;
    let out_period_ms = f64::from(out_prepared.period_frames) / f64::from(sr) * 1000.0;
    let in_hw_ms = in_period_ms.max(in_prepared.stream_latency_ms);
    let out_hw_ms = out_period_ms.max(out_prepared.stream_latency_ms);
    let hardware_latency_ms = ((in_hw_ms + out_hw_ms) * 100.0).round() / 100.0;

    let in_channels = in_prepared.format.channels;
    let out_channels = out_prepared.format.channels;

    // SAFETY: Both `IAudioClient`s are fully initialized with event handles bound.
    unsafe {
        in_prepared
            .audio_client
            .Start()
            .map_err(|e| format!("Could not start {in_name}: {e}"))?;
        if let Err(e) = out_prepared.audio_client.Start() {
            let _ = in_prepared.audio_client.Stop();
            return Err(format!("Could not start {out_name}: {e}"));
        }
    }

    let in_client = SendClient(in_prepared.audio_client);
    let cap_client = SendClient(capture_client);
    let in_event = SendHandle(in_prepared.event);
    let in_stop_worker = SendHandle(in_stop);
    let in_fmt = in_prepared.format;
    let in_ring = Arc::clone(&ring);
    let in_meters = Arc::clone(meters);
    let in_thread = thread::Builder::new()
        .name("gt_wasapi_rig_in".into())
        .spawn(move || {
            run_capture_loop(
                in_client,
                cap_client,
                in_event,
                in_stop_worker,
                in_fmt,
                &in_ring,
                &in_meters,
            );
        })
        .map_err(|e| format!("Could not spawn WASAPI input thread: {e}"))?;

    let out_client = SendClient(out_prepared.audio_client);
    let ren_client = SendClient(render_client);
    let out_event = SendHandle(out_prepared.event);
    let out_stop_worker = SendHandle(out_stop);
    let out_fmt = out_prepared.format;
    let out_max_frames = out_prepared.buffer_frames;
    let out_exclusive = out_prepared.is_exclusive;
    let chain = RigChain::new(sr as f32);
    let state = OutputState {
        ring,
        policy,
        chain,
        rig_rx,
        garbage_tx,
        meters: Arc::clone(meters),
        started: false,
        rendered: 0,
        warmup_frames: u64::from(sr) / 2,
        left: vec![0.0; MAX_BLOCK],
        right: vec![0.0; MAX_BLOCK],
    };
    let out_thread = match thread::Builder::new()
        .name("gt_wasapi_rig_out".into())
        .spawn(move || {
            run_render_loop(
                out_client,
                ren_client,
                out_event,
                out_stop_worker,
                out_fmt,
                out_max_frames,
                out_exclusive,
                state,
            );
        }) {
        Ok(t) => t,
        Err(e) => {
            // SAFETY: Signals `in_thread` to stop and cleans up handles on spawn failure.
            unsafe {
                let _ = SetEvent(in_stop);
                let _ = CloseHandle(out_stop);
            }
            let _ = in_thread.join();
            // SAFETY: `in_thread` has joined, so `in_stop` is no longer referenced.
            unsafe {
                let _ = CloseHandle(in_stop);
            }
            return Err(format!("Could not spawn WASAPI output thread: {e}"));
        }
    };

    let status = LiveRigStatus {
        running: true,
        driver_id: "wasapi".into(),
        input_is_interface: is_guitar_interface_or_modeler(&in_name),
        input_device: Some(in_name),
        output_device: Some(out_name),
        sample_rate: sr,
        buffer_frames: period_frames,
        input_channels: in_channels,
        output_channels: out_channels,
        hardware_latency_ms,
        ..LiveRigStatus::default()
    };

    Ok((
        WasapiStreams {
            in_stop: SendHandle(in_stop),
            out_stop: SendHandle(out_stop),
            in_thread: Some(in_thread),
            out_thread: Some(out_thread),
        },
        status,
        rig_tx,
    ))
}

fn select_endpoint(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    requested_name: Option<&str>,
) -> Option<(IMMDevice, String)> {
    let mut devices = Vec::new();
    // SAFETY: `enumerator` is a valid COM `IMMDeviceEnumerator`.
    if let Ok(collection) = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) } {
        // SAFETY: `collection` is a valid `IMMDeviceCollection`.
        let count = unsafe { collection.GetCount().unwrap_or(0) };
        for i in 0..count {
            // SAFETY: `i < count`.
            if let Ok(dev) = unsafe { collection.Item(i) } {
                let name = read_device_name(&dev).unwrap_or_else(|| "Audio Device".into());
                devices.push((dev, name));
            }
        }
    }
    if let Some(req) = requested_name.filter(|s| !s.trim().is_empty())
        && let Some(found) = devices.iter().find(|(_, n)| n == req)
    {
        return Some(found.clone());
    }
    if let Some(iface) = devices
        .iter()
        .find(|(_, n)| is_guitar_interface_or_modeler(n))
    {
        return Some(iface.clone());
    }
    // SAFETY: `enumerator` is a valid COM `IMMDeviceEnumerator`.
    if let Ok(default_dev) = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) } {
        let name = read_device_name(&default_dev).unwrap_or_else(|| "Audio Device".into());
        return Some((default_dev, name));
    }
    devices.into_iter().next()
}

fn read_device_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: Opens read-only property store and reads `DEVPKEY_Device_FriendlyName`.
    let prop = unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        store
            .GetValue(ptr::from_ref(&DEVPKEY_Device_FriendlyName).cast())
            .ok()?
    };
    let name = prop.to_string();
    (!name.is_empty()).then_some(name)
}

fn parse_wave_format(wf: &WAVEFORMATEX) -> Option<StreamFormatInfo> {
    let format = match (wf.wBitsPerSample, u32::from(wf.wFormatTag)) {
        (16, WAVE_FORMAT_PCM) => WasapiFormat::I16,
        (32, WAVE_FORMAT_IEEE_FLOAT) => WasapiFormat::F32,
        (bits, WAVE_FORMAT_EXTENSIBLE) => {
            // SAFETY: `wFormatTag == WAVE_FORMAT_EXTENSIBLE` guarantees `wf` is the prefix of a `WAVEFORMATEXTENSIBLE`.
            let ext = unsafe { &*ptr::from_ref(wf).cast::<WAVEFORMATEXTENSIBLE>() };
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                WasapiFormat::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                match bits {
                    16 => WasapiFormat::I16,
                    24 => WasapiFormat::I24,
                    32 => WasapiFormat::I32,
                    _ => return None,
                }
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(StreamFormatInfo {
        format,
        channels: wf.nChannels,
        sample_rate: wf.nSamplesPerSec,
        bytes_per_frame: wf.nBlockAlign,
    })
}

fn make_extensible_format(
    channels: u16,
    sample_rate: u32,
    channel_mask: u32,
    bits_per_sample: u16,
    valid_bits: u16,
    is_float: bool,
) -> WAVEFORMATEXTENSIBLE {
    let block_align = channels * (bits_per_sample / 8);
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: bits_per_sample,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: valid_bits,
        },
        dwChannelMask: channel_mask,
        SubFormat: if is_float {
            KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else {
            KSDATAFORMAT_SUBTYPE_PCM
        },
    }
}

fn find_exclusive_format(
    client: &IAudioClient,
    mix: &WAVEFORMATEX,
) -> Option<(WAVEFORMATEXTENSIBLE, StreamFormatInfo)> {
    let channel_mask = if u32::from(mix.wFormatTag) == WAVE_FORMAT_EXTENSIBLE {
        // SAFETY: `wFormatTag == WAVE_FORMAT_EXTENSIBLE` guarantees `mix` is a `WAVEFORMATEXTENSIBLE`.
        unsafe { (*ptr::from_ref(mix).cast::<WAVEFORMATEXTENSIBLE>()).dwChannelMask }
    } else if mix.nChannels == 1 {
        0x4
    } else {
        0x3
    };
    let candidates = [
        make_extensible_format(
            mix.nChannels,
            mix.nSamplesPerSec,
            channel_mask,
            32,
            32,
            true,
        ),
        make_extensible_format(
            mix.nChannels,
            mix.nSamplesPerSec,
            channel_mask,
            32,
            32,
            false,
        ),
        make_extensible_format(
            mix.nChannels,
            mix.nSamplesPerSec,
            channel_mask,
            32,
            24,
            false,
        ),
        make_extensible_format(
            mix.nChannels,
            mix.nSamplesPerSec,
            channel_mask,
            24,
            24,
            false,
        ),
        make_extensible_format(
            mix.nChannels,
            mix.nSamplesPerSec,
            channel_mask,
            16,
            16,
            false,
        ),
    ];
    for cand in candidates {
        // SAFETY: `cand.Format` is a valid `WAVEFORMATEXTENSIBLE` header for exclusive format probing.
        let supported = unsafe {
            client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &raw const cand.Format, None)
                == S_OK
        };
        if supported && let Some(info) = parse_wave_format(&cand.Format) {
            return Some((cand, info));
        }
    }
    None
}

fn try_open_exclusive(
    device: &IMMDevice,
    mix: &WAVEFORMATEX,
    requested_frames: u32,
    min_hns: i64,
) -> Option<(IAudioClient, StreamFormatInfo, u32)> {
    // SAFETY: Activates an `IAudioClient` on a valid `IMMDevice`.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
    let (ext_fmt, fmt_info) = find_exclusive_format(&client, mix)?;
    let req_hns = ((f64::from(requested_frames) / f64::from(fmt_info.sample_rate)) * 10_000_000.0)
        .ceil() as i64;
    let period_hns = req_hns.max(min_hns);

    // SAFETY: Exclusive event-driven initialization with a probed format.
    let init_res = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            period_hns,
            period_hns,
            &raw const ext_fmt.Format,
            None,
        )
    };
    match init_res {
        Ok(()) => {
            // SAFETY: `client` is initialized.
            let buf = unsafe { client.GetBufferSize() }.ok()?;
            Some((client, fmt_info, buf))
        }
        Err(err) if err.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
            // SAFETY: Official WASAPI exclusive alignment protocol: read aligned frame count then re-init.
            let aligned_frames = unsafe { client.GetBufferSize() }.ok()?;
            let aligned_hns = ((10_000_000.0 * f64::from(aligned_frames))
                / f64::from(fmt_info.sample_rate)
                + 0.5) as i64;
            drop(client);
            // SAFETY: Re-activates a fresh `IAudioClient` with the hardware-aligned period.
            let client2: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
            // SAFETY: Initializes with the driver's aligned period duration.
            unsafe {
                client2.Initialize(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    aligned_hns,
                    aligned_hns,
                    &raw const ext_fmt.Format,
                    None,
                )
            }
            .ok()?;
            // SAFETY: `client2` is initialized.
            let buf = unsafe { client2.GetBufferSize() }.ok()?;
            Some((client2, fmt_info, buf))
        }
        Err(_) => None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Negotiates exclusive, IAudioClient3 low-latency shared, and legacy shared WASAPI modes"
)]
fn prepare_client(
    device: &IMMDevice,
    requested_frames: u32,
    label: &str,
) -> Result<PreparedClient, String> {
    // SAFETY: Activates `IAudioClient3` (or falls back to `IAudioClient`) on a valid `IMMDevice`.
    let client3: Result<IAudioClient3, _> = unsafe { device.Activate(CLSCTX_ALL, None) };
    let (mut audio_client, client3_opt): (IAudioClient, Option<IAudioClient3>) =
        if let Ok(c3) = client3 {
            let base: IAudioClient = c3
                .cast()
                .map_err(|e| format!("Could not cast WASAPI {label} client: {e}"))?;
            (base, Some(c3))
        } else {
            // SAFETY: Fallback activation of base `IAudioClient`.
            let base: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|e| format!("Could not activate WASAPI {label} client: {e}"))?;
            (base, None)
        };

    // SAFETY: `GetMixFormat` returns a COM-allocated `WAVEFORMATEX` freed by `WaveFormatPtr`.
    let mix_ptr = unsafe { audio_client.GetMixFormat() }
        .map_err(|e| format!("Could not read WASAPI {label} mix format: {e}"))?;
    let mix = WaveFormatPtr(mix_ptr);
    // SAFETY: `GetMixFormat` returned a non-null, valid `WAVEFORMATEX`.
    let mut format = parse_wave_format(unsafe { &*mix.0 })
        .ok_or_else(|| format!("Unsupported WASAPI {label} mix format."))?;

    let (mut shared_def, mut shared_fund, mut shared_min, mut shared_max) =
        (0u32, 0u32, 0u32, 0u32);
    let has_shared_periods = client3_opt.as_ref().is_some_and(|c3| {
        // SAFETY: `mix.0` is valid and all four period out-pointers are writable.
        unsafe {
            c3.GetSharedModeEnginePeriod(
                mix.0,
                &raw mut shared_def,
                &raw mut shared_fund,
                &raw mut shared_min,
                &raw mut shared_max,
            )
            .is_ok()
        }
    });

    let (mut dev_def_hns, mut dev_min_hns) = (0i64, 0i64);
    // SAFETY: Valid `IAudioClient` and writable out-pointers.
    let _ = unsafe {
        audio_client.GetDevicePeriod(Some(&raw mut dev_def_hns), Some(&raw mut dev_min_hns))
    };
    let dev_min_frames = if dev_min_hns > 0 {
        ((dev_min_hns as f64 / 10_000_000.0) * f64::from(format.sample_rate)).round() as u32
    } else {
        0
    };

    let mut initialized = false;
    let mut is_exclusive = false;
    let mut active_period_frames = 0u32;

    let shared_too_large = !has_shared_periods || shared_min > requested_frames.max(256);
    let exclusive_can_beat_shared = dev_min_hns > 0
        && dev_min_frames > 0
        && (!has_shared_periods || dev_min_frames < shared_min);
    if shared_too_large && exclusive_can_beat_shared {
        // SAFETY: `mix.0` is a valid `WAVEFORMATEX`.
        let mix_ref = unsafe { &*mix.0 };
        if let Some((excl_client, excl_fmt, excl_period)) =
            try_open_exclusive(device, mix_ref, requested_frames, dev_min_hns)
        {
            audio_client = excl_client;
            format = excl_fmt;
            active_period_frames = excl_period;
            initialized = true;
            is_exclusive = true;
        }
    }

    if !initialized
        && has_shared_periods
        && let Some(ref c3) = client3_opt
    {
        let target = snap_shared_period(
            requested_frames,
            shared_def,
            shared_fund,
            shared_min,
            shared_max,
        );
        // SAFETY: Initializes `IAudioClient3` in low-latency shared mode with a snapped period.
        let shared_res = unsafe {
            c3.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, target, mix.0, None)
        };
        match shared_res {
            Ok(()) => {
                initialized = true;
                active_period_frames = target;
            }
            Err(err) if err.code() == AUDCLNT_E_ENGINE_PERIODICITY_LOCKED => {
                let mut cur_fmt: *mut WAVEFORMATEX = ptr::null_mut();
                let mut cur_period = 0u32;
                // SAFETY: Queries the locked shared-mode engine period; `cur_fmt` is freed by `WaveFormatPtr`.
                let got_cur = unsafe {
                    c3.GetCurrentSharedModeEnginePeriod(&raw mut cur_fmt, &raw mut cur_period)
                        .is_ok()
                };
                if got_cur {
                    let _guard = WaveFormatPtr(cur_fmt);
                    if cur_period > 0 {
                        // SAFETY: Re-initializes with the currently locked engine period.
                        let ok = unsafe {
                            c3.InitializeSharedAudioStream(
                                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                cur_period,
                                mix.0,
                                None,
                            )
                            .is_ok()
                        };
                        if ok {
                            initialized = true;
                            active_period_frames = cur_period;
                        }
                    }
                }
            }
            Err(_) => {}
        }
    }

    if !initialized {
        // SAFETY: Fallback standard WASAPI shared-mode initialization.
        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                0,
                0,
                mix.0,
                None,
            )
        }
        .map_err(|e| format!("Could not initialize WASAPI {label} stream: {e}"))?;
    }

    if active_period_frames == 0
        && !is_exclusive
        && let Some(ref c3) = client3_opt
    {
        let mut cur_fmt: *mut WAVEFORMATEX = ptr::null_mut();
        let mut cur_period = 0u32;
        // SAFETY: Queries active shared-mode period; `cur_fmt` is freed by `WaveFormatPtr`.
        if unsafe {
            c3.GetCurrentSharedModeEnginePeriod(&raw mut cur_fmt, &raw mut cur_period)
                .is_ok()
        } {
            let _guard = WaveFormatPtr(cur_fmt);
            if cur_period > 0 {
                active_period_frames = cur_period;
            }
        }
    }
    if active_period_frames == 0 && dev_def_hns > 0 {
        active_period_frames =
            ((dev_def_hns as f64 / 10_000_000.0) * f64::from(format.sample_rate)).round() as u32;
    }

    // SAFETY: `audio_client` is initialized.
    let buffer_frames = unsafe { audio_client.GetBufferSize() }
        .map_err(|e| format!("Could not query WASAPI {label} buffer size: {e}"))?;
    if active_period_frames == 0 {
        active_period_frames = buffer_frames.max(16);
    }

    // SAFETY: `audio_client` is initialized.
    let stream_latency_ms = unsafe { audio_client.GetStreamLatency() }
        .map_or(0.0, |hns| (hns.max(0) as f64) / 10_000.0);

    // SAFETY: Creates an auto-reset Win32 event and binds it to `audio_client`.
    let event = unsafe { CreateEventW(None, false, false, None) }
        .map_err(|e| format!("Could not create WASAPI {label} event: {e}"))?;
    // SAFETY: `event` is a valid Win32 event handle.
    if let Err(e) = unsafe { audio_client.SetEventHandle(event) } {
        // SAFETY: Closes `event` on bind failure.
        unsafe {
            let _ = CloseHandle(event);
        }
        return Err(format!("Could not bind WASAPI {label} event: {e}"));
    }

    Ok(PreparedClient {
        audio_client,
        event,
        format,
        period_frames: active_period_frames,
        buffer_frames,
        stream_latency_ms,
        is_exclusive,
    })
}

#[expect(
    clippy::cast_ptr_alignment,
    reason = "WASAPI guarantees capture buffers are aligned to the negotiated sample format"
)]
fn push_captured_frames(
    buf_ptr: *const u8,
    frames_read: u32,
    is_silent: bool,
    fmt: StreamFormatInfo,
    ch: usize,
    ring: &SampleRing,
) -> f32 {
    let channels = usize::from(fmt.channels.max(1));
    let mut peak = 0.0f32;
    if is_silent || buf_ptr.is_null() {
        for _ in 0..frames_read {
            ring.push(0.0);
        }
        return 0.0;
    }
    let count = frames_read as usize * channels;
    match fmt.format {
        WasapiFormat::F32 => {
            // SAFETY: WASAPI capture buffer contains `frames_read * channels` `f32` samples.
            let samples = unsafe { slice::from_raw_parts(buf_ptr.cast::<f32>(), count) };
            for frame in samples.chunks_exact(channels) {
                let x = frame[ch];
                peak = peak.max(x.abs());
                ring.push(x);
            }
        }
        WasapiFormat::I32 => {
            // SAFETY: WASAPI capture buffer contains `frames_read * channels` `i32` samples.
            let samples = unsafe { slice::from_raw_parts(buf_ptr.cast::<i32>(), count) };
            for frame in samples.chunks_exact(channels) {
                let x = (f64::from(frame[ch]) / 2_147_483_648.0) as f32;
                peak = peak.max(x.abs());
                ring.push(x);
            }
        }
        WasapiFormat::I24 => {
            // SAFETY: WASAPI capture buffer contains `frames_read * channels * 3` bytes.
            let bytes =
                unsafe { slice::from_raw_parts(buf_ptr, frames_read as usize * channels * 3) };
            let frame_stride = channels * 3;
            for frame in bytes.chunks_exact(frame_stride) {
                let off = ch * 3;
                let raw = (i32::from(frame[off]) << 8)
                    | (i32::from(frame[off + 1]) << 16)
                    | (i32::from(frame[off + 2]) << 24);
                let x = (f64::from(raw) / 2_147_483_648.0) as f32;
                peak = peak.max(x.abs());
                ring.push(x);
            }
        }
        WasapiFormat::I16 => {
            // SAFETY: WASAPI capture buffer contains `frames_read * channels` `i16` samples.
            let samples = unsafe { slice::from_raw_parts(buf_ptr.cast::<i16>(), count) };
            for frame in samples.chunks_exact(channels) {
                let x = f32::from(frame[ch]) / 32_768.0;
                peak = peak.max(x.abs());
                ring.push(x);
            }
        }
    }
    peak
}

fn run_capture_loop(
    audio_client: SendClient<IAudioClient>,
    capture_client: SendClient<IAudioCaptureClient>,
    audio_event: SendHandle,
    stop_event: SendHandle,
    fmt: StreamFormatInfo,
    ring: &SampleRing,
    meters: &Meters,
) {
    let _com = ComGuard::init_mta();
    let _pro_audio = ProAudioGuard::enter();
    {
        let audio_client = audio_client;
        let capture_client = capture_client;
        let handles = [stop_event.0, audio_event.0];
        let channels = usize::from(fmt.channels.max(1));

        'outer: loop {
            // SAFETY: Both event handles are valid for the lifetime of this loop.
            let wait = unsafe { WaitForMultipleObjectsEx(&handles, false, INFINITE, false) };
            if wait != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                break;
            }
            loop {
                // SAFETY: `capture_client` is a valid started WASAPI capture service.
                let packet_frames = match unsafe { capture_client.0.GetNextPacketSize() } {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(err) => {
                        if err.code() != AUDCLNT_E_DEVICE_INVALIDATED {
                            eprintln!("live rig WASAPI input error: {err}");
                        }
                        break 'outer;
                    }
                };

                let mut buf_ptr: *mut u8 = ptr::null_mut();
                let mut frames_read = packet_frames;
                let mut flags = 0u32;
                // SAFETY: Acquires the next captured packet; released via `ReleaseBuffer` below.
                let res = unsafe {
                    capture_client.0.GetBuffer(
                        &raw mut buf_ptr,
                        &raw mut frames_read,
                        &raw mut flags,
                        None,
                        None,
                    )
                };
                if let Err(err) = res {
                    eprintln!("live rig WASAPI capture GetBuffer error: {err}");
                    break;
                }

                if frames_read > 0 {
                    meters
                        .observed_in_frames
                        .store(frames_read, Ordering::Relaxed);
                    let ch =
                        (meters.input_channel.load(Ordering::Relaxed) as usize).min(channels - 1);
                    let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    let peak = push_captured_frames(buf_ptr, frames_read, is_silent, fmt, ch, ring);
                    let prev = f32::from_bits(meters.input_peak_bits.load(Ordering::Relaxed));
                    if peak > prev {
                        meters
                            .input_peak_bits
                            .store(peak.to_bits(), Ordering::Relaxed);
                    }
                }

                // SAFETY: Releases the packet acquired by `GetBuffer`.
                if let Err(err) = unsafe { capture_client.0.ReleaseBuffer(frames_read) } {
                    eprintln!("live rig WASAPI capture ReleaseBuffer error: {err}");
                    break;
                }
            }
        }

        // SAFETY: Stop stream, release COM interfaces, then close event handle before `CoUninitialize`.
        unsafe {
            let _ = audio_client.0.Stop();
        }
        drop(capture_client);
        drop(audio_client);
        // SAFETY: `audio_client` has been released so `audio_event` is no longer referenced.
        unsafe {
            let _ = CloseHandle(audio_event.0);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Dedicated render thread entrypoint receiving owned WASAPI handles and DSP state"
)]
fn run_render_loop(
    audio_client: SendClient<IAudioClient>,
    render_client: SendClient<IAudioRenderClient>,
    audio_event: SendHandle,
    stop_event: SendHandle,
    fmt: StreamFormatInfo,
    max_frames: u32,
    is_exclusive: bool,
    mut state: OutputState,
) {
    let _com = ComGuard::init_mta();
    let _pro_audio = ProAudioGuard::enter();
    {
        let audio_client = audio_client;
        let render_client = render_client;
        let handles = [stop_event.0, audio_event.0];
        let channels = usize::from(fmt.channels.max(1));

        loop {
            // SAFETY: Both event handles are valid for the lifetime of this loop.
            let wait = unsafe { WaitForMultipleObjectsEx(&handles, false, INFINITE, false) };
            if wait != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                break;
            }

            let avail = if is_exclusive {
                max_frames
            } else {
                // SAFETY: `audio_client` is a valid started WASAPI render client.
                let padding = match unsafe { audio_client.0.GetCurrentPadding() } {
                    Ok(p) => p,
                    Err(err) => {
                        if err.code() != AUDCLNT_E_DEVICE_INVALIDATED {
                            eprintln!("live rig WASAPI output padding error: {err}");
                        }
                        break;
                    }
                };
                max_frames.saturating_sub(padding)
            };
            if avail == 0 {
                continue;
            }

            // SAFETY: Acquires `avail` writable frames; released via `ReleaseBuffer` below.
            let buf_ptr = match unsafe { render_client.0.GetBuffer(avail) } {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("live rig WASAPI output GetBuffer error: {err}");
                    break;
                }
            };

            state.apply_commands();
            let total_frames = avail as usize;
            let mut offset = 0usize;
            while offset < total_frames {
                let n = (total_frames - offset).min(MAX_BLOCK);
                state.render(n);
                let out_pair = state.meters.output_pair.load(Ordering::Relaxed) as usize;
                write_interleaved(
                    buf_ptr,
                    fmt.format,
                    channels,
                    out_pair,
                    offset,
                    &state.left[..n],
                    &state.right[..n],
                );
                offset += n;
            }

            // SAFETY: Releases the `avail` frames filled above.
            if let Err(err) = unsafe { render_client.0.ReleaseBuffer(avail, 0) } {
                eprintln!("live rig WASAPI output ReleaseBuffer error: {err}");
                break;
            }
        }

        // SAFETY: Stop stream, release COM interfaces, then close event handle before `CoUninitialize`.
        unsafe {
            let _ = audio_client.0.Stop();
        }
        drop(render_client);
        drop(audio_client);
        // SAFETY: `audio_client` has been released so `audio_event` is no longer referenced.
        unsafe {
            let _ = CloseHandle(audio_event.0);
        }
    }
}

#[expect(
    clippy::cast_ptr_alignment,
    reason = "WASAPI guarantees render buffers are aligned to the negotiated sample format"
)]
fn write_interleaved(
    buf_ptr: *mut u8,
    format: WasapiFormat,
    channels: usize,
    output_pair: usize,
    frame_offset: usize,
    left: &[f32],
    right: &[f32],
) {
    let start = frame_offset * channels;
    let count = left.len() * channels;
    let max_pair = (channels / 2).saturating_sub(1);
    let left_ch = if channels <= 1 {
        0
    } else {
        output_pair.min(max_pair) * 2
    };
    let right_ch = (left_ch + 1).min(channels.saturating_sub(1));
    match format {
        WasapiFormat::F32 => {
            // SAFETY: WASAPI render buffer has at least `(frame_offset + left.len()) * channels` `f32`s.
            let out = unsafe { slice::from_raw_parts_mut(buf_ptr.cast::<f32>().add(start), count) };
            for ((frame, &l), &r) in out.chunks_exact_mut(channels).zip(left).zip(right) {
                frame.fill(0.0);
                if channels == 1 {
                    frame[0] = f32::midpoint(l, r);
                } else {
                    frame[left_ch] = l;
                    frame[right_ch] = r;
                }
            }
        }
        WasapiFormat::I32 => {
            // SAFETY: WASAPI render buffer has at least `(frame_offset + left.len()) * channels` `i32`s.
            let out = unsafe { slice::from_raw_parts_mut(buf_ptr.cast::<i32>().add(start), count) };
            let to_i32 = |s: f32| (f64::from(s.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32;
            for ((frame, &l), &r) in out.chunks_exact_mut(channels).zip(left).zip(right) {
                frame.fill(0);
                if channels == 1 {
                    frame[0] = to_i32(f32::midpoint(l, r));
                } else {
                    frame[left_ch] = to_i32(l);
                    frame[right_ch] = to_i32(r);
                }
            }
        }
        WasapiFormat::I24 => {
            // SAFETY: WASAPI render buffer has at least `(frame_offset + left.len()) * channels * 3` bytes.
            let out = unsafe { slice::from_raw_parts_mut(buf_ptr.add(start * 3), count * 3) };
            let write_i24 = |dst: &mut [u8], s: f32| {
                let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                let b = v.to_le_bytes();
                dst[0] = b[0];
                dst[1] = b[1];
                dst[2] = b[2];
            };
            let stride = channels * 3;
            for ((frame, &l), &r) in out.chunks_exact_mut(stride).zip(left).zip(right) {
                frame.fill(0);
                if channels == 1 {
                    write_i24(&mut frame[0..3], f32::midpoint(l, r));
                } else {
                    let lo = left_ch * 3;
                    let ro = right_ch * 3;
                    write_i24(&mut frame[lo..lo + 3], l);
                    write_i24(&mut frame[ro..ro + 3], r);
                }
            }
        }
        WasapiFormat::I16 => {
            // SAFETY: WASAPI render buffer has at least `(frame_offset + left.len()) * channels` `i16`s.
            let out = unsafe { slice::from_raw_parts_mut(buf_ptr.cast::<i16>().add(start), count) };
            let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            for ((frame, &l), &r) in out.chunks_exact_mut(channels).zip(left).zip(right) {
                frame.fill(0);
                if channels == 1 {
                    frame[0] = to_i16(f32::midpoint(l, r));
                } else {
                    frame[left_ch] = to_i16(l);
                    frame[right_ch] = to_i16(r);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_requested_buffer_to_valid_shared_period_multiples() {
        assert_eq!(snap_shared_period(32, 480, 32, 64, 480), 64);
        assert_eq!(snap_shared_period(64, 480, 32, 64, 480), 64);
        assert_eq!(snap_shared_period(128, 480, 32, 64, 480), 128);
        assert_eq!(snap_shared_period(256, 480, 32, 64, 480), 256);

        assert_eq!(snap_shared_period(32, 480, 128, 128, 480), 128);
        assert_eq!(snap_shared_period(64, 480, 128, 128, 480), 128);
        assert_eq!(snap_shared_period(128, 480, 128, 128, 480), 128);
        assert_eq!(snap_shared_period(200, 480, 128, 128, 480), 256);
        assert_eq!(snap_shared_period(400, 480, 128, 128, 480), 384);

        assert_eq!(snap_shared_period(64, 441, 441, 441, 441), 441);
        assert_eq!(snap_shared_period(64, 441, 0, 0, 0), 441);
    }

    #[test]
    #[ignore = "Hardware diagnostic requiring active WASAPI audio devices"]
    fn inspect_wasapi_periods_on_real_devices() {
        let _com = ComGuard::init_mta().unwrap();
        // SAFETY: Test-only COM device enumeration.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.unwrap();
        for (label, flow) in [("INPUT", eCapture), ("OUTPUT", eRender)] {
            if let Some((dev, name)) = select_endpoint(&enumerator, flow, None) {
                // SAFETY: Test-only inspection of WASAPI period bounds.
                unsafe {
                    let c3: IAudioClient3 = dev.Activate(CLSCTX_ALL, None).unwrap();
                    let mix = WaveFormatPtr(c3.GetMixFormat().unwrap());
                    let fmt = parse_wave_format(&*mix.0).unwrap();
                    let (mut def_p, mut fund_p, mut min_p, mut max_p) = (0, 0, 0, 0);
                    let shared_res = c3.GetSharedModeEnginePeriod(
                        mix.0,
                        &raw mut def_p,
                        &raw mut fund_p,
                        &raw mut min_p,
                        &raw mut max_p,
                    );
                    let (mut def_hns, mut min_hns) = (0i64, 0i64);
                    let dev_res =
                        c3.GetDevicePeriod(Some(&raw mut def_hns), Some(&raw mut min_hns));
                    println!(
                        "{label} '{name}': sr={} ch={} fmt={:?} | shared={shared_res:?} (def={def_p}, fund={fund_p}, min={min_p}, max={max_p}) | dev_period={dev_res:?} (def={:.2}ms, min={:.2}ms)",
                        fmt.sample_rate,
                        fmt.channels,
                        fmt.format,
                        def_hns as f64 / 10_000.0,
                        min_hns as f64 / 10_000.0
                    );
                }
            }
        }
    }
}
