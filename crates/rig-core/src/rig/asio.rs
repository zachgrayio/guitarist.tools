//! Pure-Rust Windows ASIO 2.3 backend loaded dynamically via the Windows Registry and COM.
//!
//! No Steinberg ASIO SDK is needed at compile time. Installed ASIO drivers are discovered under
//! `HKLM\SOFTWARE\ASIO`, instantiated as in-process STA COM servers, and driven via a synchronized
//! full-duplex `bufferSwitch` callback — eliminating the input→output ring cushion entirely.

use std::ffi::{CStr, OsString, c_char, c_void};
use std::os::windows::ffi::OsStringExt;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};

use super::chain::{MAX_BLOCK, RigChain};
use super::engine::{Garbage, LiveRigStartConfig, LiveRigStatus, Meters, RigCommand};
use crate::devices::is_guitar_interface_or_modeler;

// ASIO error codes
const ASE_OK: i32 = 0;
const ASE_SUCCESS: i32 = 0x3f48_47a0;

// ASIO message selectors
const K_ASIO_SELECTOR_SUPPORTED: i32 = 1;
const K_ASIO_ENGINE_VERSION: i32 = 2;
const K_ASIO_RESET_REQUEST: i32 = 3;
const K_ASIO_BUFFER_SIZE_CHANGE: i32 = 4;
const K_ASIO_RESYNC_REQUEST: i32 = 5;
const K_ASIO_LATENCIES_CHANGED: i32 = 6;
const K_ASIO_SUPPORTS_TIME_INFO: i32 = 7;

// ASIO sample types (LSB = little-endian on x86_64 Windows)
const ASIOST_INT16_LSB: i32 = 16;
const ASIOST_INT24_LSB: i32 = 17;
const ASIOST_INT32_LSB: i32 = 18;
const ASIOST_FLOAT32_LSB: i32 = 19;
const ASIOST_FLOAT64_LSB: i32 = 20;
const ASIOST_INT32_LSB16: i32 = 24;
const ASIOST_INT32_LSB18: i32 = 25;
const ASIOST_INT32_LSB20: i32 = 26;
const ASIOST_INT32_LSB24: i32 = 27;

#[repr(C)]
#[derive(Clone, Copy)]
struct AsioBufferInfo {
    is_input: i32,
    channel_num: i32,
    buffers: [*mut c_void; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AsioChannelInfo {
    channel: i32,
    is_input: i32,
    is_active: i32,
    channel_group: i32,
    sample_type: i32,
    name: [c_char; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AsioCallbacks {
    buffer_switch: unsafe extern "C" fn(double_buffer_index: i32, direct_process: i32),
    sample_rate_did_change: unsafe extern "C" fn(s_rate: f64),
    asio_message:
        unsafe extern "C" fn(selector: i32, value: i32, message: *mut c_void, opt: *mut f64) -> i32,
    buffer_switch_time_info: unsafe extern "C" fn(
        params: *mut c_void,
        double_buffer_index: i32,
        direct_process: i32,
    ) -> *mut c_void,
}

/// Raw COM vtable for Steinberg's `IASIO` interface on `x86_64` Windows.
#[repr(C)]
struct IAsioVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    init: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    get_driver_name: unsafe extern "system" fn(*mut c_void, *mut c_char),
    get_driver_version: unsafe extern "system" fn(*mut c_void) -> i32,
    get_error_message: unsafe extern "system" fn(*mut c_void, *mut c_char),
    start: unsafe extern "system" fn(*mut c_void) -> i32,
    stop: unsafe extern "system" fn(*mut c_void) -> i32,
    get_channels: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    get_latencies: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    get_buffer_size:
        unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    can_sample_rate: unsafe extern "system" fn(*mut c_void, f64) -> i32,
    get_sample_rate: unsafe extern "system" fn(*mut c_void, *mut f64) -> i32,
    set_sample_rate: unsafe extern "system" fn(*mut c_void, f64) -> i32,
    get_clock_sources: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i32) -> i32,
    set_clock_source: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    get_sample_position: unsafe extern "system" fn(*mut c_void, *mut i64, *mut i64) -> i32,
    get_channel_info: unsafe extern "system" fn(*mut c_void, *mut AsioChannelInfo) -> i32,
    create_buffers: unsafe extern "system" fn(
        *mut c_void,
        *mut AsioBufferInfo,
        i32,
        i32,
        *const AsioCallbacks,
    ) -> i32,
    dispose_buffers: unsafe extern "system" fn(*mut c_void) -> i32,
    control_panel: unsafe extern "system" fn(*mut c_void) -> i32,
    future: unsafe extern "system" fn(*mut c_void, i32, *mut c_void) -> i32,
    output_ready: unsafe extern "system" fn(*mut c_void) -> i32,
}

#[repr(C)]
struct IAsioRaw {
    vtbl: *const IAsioVtbl,
}

struct IAsio {
    ptr: *mut IAsioRaw,
}

impl IAsio {
    fn vtbl(&self) -> &IAsioVtbl {
        // SAFETY: `self.ptr` is a live COM `IASIO` interface pointer returned by `CoCreateInstance`.
        unsafe { &*(*self.ptr).vtbl }
    }

    const fn raw(&self) -> *mut c_void {
        self.ptr.cast::<c_void>()
    }

    fn create(clsid: &GUID) -> Result<Self, String> {
        #[link(name = "ole32")]
        unsafe extern "system" {
            fn CoCreateInstance(
                rclsid: *const GUID,
                punk_outer: *mut c_void,
                dw_cls_context: u32,
                riid: *const GUID,
                ppv: *mut *mut c_void,
            ) -> HRESULT;
        }
        let mut out: *mut c_void = ptr::null_mut();
        // SAFETY: COM STA is initialized on the calling thread; ASIO drivers use CLSID as IID.
        let hr = unsafe {
            CoCreateInstance(
                clsid,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER.0,
                clsid,
                &raw mut out,
            )
        };
        if hr.is_err() || out.is_null() {
            return Err(format!("CoCreateInstance failed: {hr:?}"));
        }
        Ok(Self {
            ptr: out.cast::<IAsioRaw>(),
        })
    }

    fn init(&self) -> bool {
        // SAFETY: Valid `IASIO` COM pointer on its STA thread.
        unsafe { (self.vtbl().init)(self.raw(), ptr::null_mut()) != 0 }
    }

    fn error_message(&self) -> String {
        let mut buf = [0 as c_char; 128];
        // SAFETY: ASIO writes a NUL-terminated error message (at most 124 bytes) into `buf`.
        unsafe {
            (self.vtbl().get_error_message)(self.raw(), buf.as_mut_ptr());
            CStr::from_ptr(buf.as_ptr())
                .to_string_lossy()
                .trim()
                .to_string()
        }
    }

    fn start(&self) -> i32 {
        // SAFETY: Valid `IASIO` COM pointer with buffers already created.
        unsafe { (self.vtbl().start)(self.raw()) }
    }

    fn stop(&self) -> i32 {
        // SAFETY: Valid `IASIO` COM pointer on its STA thread.
        unsafe { (self.vtbl().stop)(self.raw()) }
    }

    fn get_channels(&self) -> Result<(i32, i32), i32> {
        let (mut ins, mut outs) = (0, 0);
        // SAFETY: Valid `IASIO` COM pointer and writable stack pointers.
        let r = unsafe { (self.vtbl().get_channels)(self.raw(), &raw mut ins, &raw mut outs) };
        if r == ASE_OK { Ok((ins, outs)) } else { Err(r) }
    }

    fn get_latencies(&self) -> Result<(i32, i32), i32> {
        let (mut in_lat, mut out_lat) = (0, 0);
        // SAFETY: Valid `IASIO` COM pointer and writable stack pointers.
        let r =
            unsafe { (self.vtbl().get_latencies)(self.raw(), &raw mut in_lat, &raw mut out_lat) };
        if r == ASE_OK {
            Ok((in_lat, out_lat))
        } else {
            Err(r)
        }
    }

    fn get_buffer_size(&self) -> Result<(i32, i32, i32, i32), i32> {
        let (mut min, mut max, mut pref, mut gran) = (0, 0, 0, 0);
        // SAFETY: Valid `IASIO` COM pointer and writable stack pointers.
        let r = unsafe {
            (self.vtbl().get_buffer_size)(
                self.raw(),
                &raw mut min,
                &raw mut max,
                &raw mut pref,
                &raw mut gran,
            )
        };
        if r == ASE_OK {
            Ok((min, max, pref, gran))
        } else {
            Err(r)
        }
    }

    fn can_sample_rate(&self, sr: f64) -> bool {
        // SAFETY: Valid `IASIO` COM pointer on its STA thread.
        unsafe { (self.vtbl().can_sample_rate)(self.raw(), sr) == ASE_OK }
    }

    fn get_sample_rate(&self) -> Result<f64, i32> {
        let mut sr = 0.0;
        // SAFETY: Valid `IASIO` COM pointer and writable stack pointer.
        let r = unsafe { (self.vtbl().get_sample_rate)(self.raw(), &raw mut sr) };
        if r == ASE_OK { Ok(sr) } else { Err(r) }
    }

    fn set_sample_rate(&self, sr: f64) -> bool {
        // SAFETY: Valid `IASIO` COM pointer on its STA thread.
        unsafe { (self.vtbl().set_sample_rate)(self.raw(), sr) == ASE_OK }
    }

    fn get_channel_info(&self, channel: i32, is_input: bool) -> Result<AsioChannelInfo, i32> {
        let mut info = AsioChannelInfo {
            channel,
            is_input: i32::from(is_input),
            is_active: 0,
            channel_group: 0,
            sample_type: 0,
            name: [0; 32],
        };
        // SAFETY: Valid `IASIO` COM pointer and initialized `AsioChannelInfo`.
        let r = unsafe { (self.vtbl().get_channel_info)(self.raw(), &raw mut info) };
        if r == ASE_OK { Ok(info) } else { Err(r) }
    }

    fn create_buffers(
        &self,
        infos: &mut [AsioBufferInfo],
        buffer_size: i32,
        callbacks: &AsioCallbacks,
    ) -> Result<(), i32> {
        let num_channels = i32::try_from(infos.len()).unwrap_or(i32::MAX);
        // SAFETY: `infos` is a valid contiguous slice of `AsioBufferInfo` and `callbacks` holds valid fn pointers.
        let r = unsafe {
            (self.vtbl().create_buffers)(
                self.raw(),
                infos.as_mut_ptr(),
                num_channels,
                buffer_size,
                ptr::from_ref(callbacks),
            )
        };
        if r == ASE_OK || r == ASE_SUCCESS {
            Ok(())
        } else {
            Err(r)
        }
    }

    fn dispose_buffers(&self) {
        // SAFETY: Valid `IASIO` COM pointer on its STA thread.
        unsafe {
            let _ = (self.vtbl().dispose_buffers)(self.raw());
        }
    }

    fn output_ready(&self) -> bool {
        // SAFETY: Valid `IASIO` COM pointer on its STA thread.
        unsafe { (self.vtbl().output_ready)(self.raw()) == ASE_OK }
    }
}

impl Drop for IAsio {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Releases the single COM reference acquired by `CoCreateInstance`.
            unsafe {
                (self.vtbl().release)(self.raw());
            }
            self.ptr = ptr::null_mut();
        }
    }
}

#[derive(Debug, Clone)]
pub struct AsioDriverEntry {
    pub name: String,
    pub clsid: String,
}

/// Lists installed ASIO drivers registered in `HKLM\SOFTWARE\ASIO`.
pub fn list_asio_drivers() -> Vec<AsioDriverEntry> {
    let mut out = Vec::new();
    let subkey: Vec<u16> = "SOFTWARE\\ASIO\0".encode_utf16().collect();
    let mut root = HKEY::default();
    // SAFETY: `subkey` is NUL-terminated UTF-16 and `root` is a valid out-pointer.
    let open_ok = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &raw mut root,
        )
        .is_ok()
    };
    if !open_ok {
        return out;
    }

    let mut idx = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        // SAFETY: `root` is a valid open registry key and `name_buf` has `name_len` u16 elements.
        let res = unsafe {
            RegEnumKeyExW(
                root,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if res.is_err() {
            break;
        }
        idx += 1;
        let sub_name = OsString::from_wide(&name_buf[..name_len as usize])
            .to_string_lossy()
            .into_owned();
        let sub_w: Vec<u16> = sub_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut drv_key = HKEY::default();
        // SAFETY: `root` is open and `sub_w` is NUL-terminated UTF-16.
        let opened = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(sub_w.as_ptr()),
                Some(0),
                KEY_READ,
                &raw mut drv_key,
            )
            .is_ok()
        };
        if opened {
            if let Some(clsid) = read_reg_string(drv_key, "CLSID") {
                let desc = read_reg_string(drv_key, "Description").unwrap_or(sub_name);
                out.push(AsioDriverEntry { name: desc, clsid });
            }
            // SAFETY: `drv_key` was opened by `RegOpenKeyExW`.
            unsafe {
                let _ = RegCloseKey(drv_key);
            }
        }
    }

    // SAFETY: `root` was opened by `RegOpenKeyExW`.
    unsafe {
        let _ = RegCloseKey(root);
    }
    out
}

fn read_reg_string(key: HKEY, value_name: &str) -> Option<String> {
    let name_w: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut byte_len = 0u32;
    // SAFETY: Queries required byte size for a `REG_SZ` value on an open key.
    let size_ok = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&raw mut byte_len),
        )
        .is_ok()
    };
    if !size_ok || byte_len < 2 {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    // SAFETY: `buf` has at least `byte_len` bytes of writable storage for `RegGetValueW`.
    let read_ok = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&raw mut byte_len),
        )
        .is_ok()
    };
    if !read_ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(
        OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .into_owned(),
    )
}

/// Snaps a requested buffer size to the closest valid size reported by `ASIOGetBufferSize`.
pub fn snap_asio_buffer(
    requested: u32,
    min: i32,
    max: i32,
    preferred: i32,
    granularity: i32,
) -> u32 {
    let min_i = min.max(8);
    let max_i = max.max(min_i);
    let min = min_i.cast_unsigned();
    let max = max_i.cast_unsigned();
    let pref = preferred.max(8).cast_unsigned().clamp(min, max);
    if min == max {
        return min;
    }
    let req = requested.clamp(min, max);
    if granularity == -1 {
        let mut best = pref;
        let mut best_dist = u32::MAX;
        let mut size = min.next_power_of_two();
        while size <= max {
            let dist = size.abs_diff(req);
            if dist < best_dist {
                best_dist = dist;
                best = size;
            }
            match size.checked_mul(2) {
                Some(next) if next > size => size = next,
                _ => break,
            }
        }
        best
    } else if granularity > 0 {
        let g = granularity as u32;
        let offset = req.saturating_sub(min);
        let steps = (offset + g / 2) / g;
        (min + steps * g).clamp(min, max)
    } else {
        pref
    }
}

/// Ranks installed ASIO drivers for the requested device name, preferring exact/token matches and
/// dedicated hardware interfaces while skipping generic wrappers like ASIO4ALL unless requested.
pub fn rank_asio_drivers<'a>(
    drivers: &'a [AsioDriverEntry],
    requested_device: Option<&str>,
) -> Vec<&'a AsioDriverEntry> {
    let req_upper = requested_device.unwrap_or("").to_uppercase();
    let req_tokens: Vec<&str> = req_upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| {
            t.len() >= 3
                && !matches!(
                    *t,
                    "INPUT" | "OUTPUT" | "MONITOR" | "USB" | "AUDIO" | "DEVICE"
                )
        })
        .collect();

    let mut scored: Vec<(i32, &'a AsioDriverEntry)> = drivers
        .iter()
        .filter_map(|d| {
            let upper = d.name.to_uppercase();
            let is_wrapper = upper.contains("ASIO4ALL")
                || upper.contains("FL STUDIO")
                || upper.contains("REALTEK");
            let exact = !req_upper.is_empty() && upper == req_upper;
            let token_hits =
                i32::try_from(req_tokens.iter().filter(|t| upper.contains(*t)).count())
                    .unwrap_or(i32::MAX);

            if is_wrapper && !exact && token_hits == 0 {
                return None;
            }

            let mut score = 0;
            if exact {
                score += 1000;
            }
            score += token_hits * 100;
            if is_guitar_interface_or_modeler(&d.name) {
                score += 20;
            }
            Some((score, d))
        })
        .collect();

    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, d)| d).collect()
}

struct AsioCallbackState {
    chain: RigChain,
    rig_rx: Receiver<RigCommand>,
    garbage_tx: Sender<Garbage>,
    meters: Arc<Meters>,
    in_buffers: Vec<[*mut c_void; 2]>,
    in_types: Vec<i32>,
    out_buffers: Vec<[*mut c_void; 2]>,
    out_types: Vec<i32>,
    buffer_frames: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    asio_ptr: *mut IAsioRaw,
    use_output_ready: bool,
    stopped: AtomicBool,
}

static ACTIVE_STATE: AtomicPtr<AsioCallbackState> = AtomicPtr::new(ptr::null_mut());

#[expect(
    clippy::too_many_lines,
    reason = "Real-time ASIO bufferSwitch callback handles input decode, DSP, CPU timing, and output encode"
)]
unsafe extern "C" fn asio_buffer_switch(double_buffer_index: i32, _direct_process: i32) {
    let ptr = ACTIVE_STATE.load(Ordering::Acquire);
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ACTIVE_STATE` points to a live `AsioCallbackState` for the entire time between
    // `ASIOStart` and `ASIOStop`; ASIO invokes `bufferSwitch` serially on its audio thread.
    let state = unsafe { &mut *ptr };
    if state.stopped.load(Ordering::Relaxed) {
        return;
    }
    let buf_idx = (double_buffer_index & 1) as usize;
    let total = state.buffer_frames;

    while let Ok(cmd) = state.rig_rx.try_recv() {
        match cmd {
            RigCommand::Params(p) => state.chain.set_params(p),
            RigCommand::OutputOpen(open) => state.chain.set_output_open(open),
            RigCommand::Model(m) => {
                state
                    .meters
                    .model_loaded
                    .store(m.is_some(), Ordering::Relaxed);
                if let Some(old) = state.chain.set_model(m) {
                    retire(&state.garbage_tx, Garbage::Model(old));
                }
            }
            RigCommand::Ir(ir) => {
                if let Some(old) = state.chain.set_ir(ir) {
                    retire(&state.garbage_tx, Garbage::Ir(old));
                }
            }
            RigCommand::Pedals(p) => {
                if let Some(displaced) = state.chain.set_pedals(p) {
                    retire(&state.garbage_tx, Garbage::Pedals(displaced));
                }
            }
            RigCommand::Metronome(m) => state.chain.set_metronome(m),
        }
    }

    let in_ch = (state.meters.input_channel.load(Ordering::Relaxed) as usize)
        .min(state.in_buffers.len().saturating_sub(1));

    let mut offset = 0usize;
    let mut peak = 0.0f32;
    while offset < total {
        let n = (total - offset).min(MAX_BLOCK);
        if let Some(in_bufs) = state.in_buffers.get(in_ch) {
            // SAFETY: ASIO driver guarantees `in_bufs[buf_idx]` holds `total` samples of `in_types[in_ch]`.
            peak = peak.max(unsafe {
                read_asio_samples(
                    in_bufs[buf_idx],
                    state.in_types[in_ch],
                    offset,
                    &mut state.left[..n],
                )
            });
        } else {
            state.left[..n].fill(0.0);
        }

        state.meters.push_pitch_samples(&state.left[..n]);
        let t0 = Instant::now();
        state
            .chain
            .process_stereo(&mut state.left[..n], &mut state.right[..n]);
        state
            .meters
            .record_dsp_load(t0.elapsed(), n, state.chain.sample_rate());
        state
            .meters
            .input_gate_clamping
            .store(state.chain.is_input_gate_clamping(), Ordering::Relaxed);
        state
            .meters
            .publish_metronome(state.chain.metronome_status());
        if let Some(old) = state.chain.take_retired_pedals() {
            retire(&state.garbage_tx, Garbage::Pedals(old));
        }

        if state.out_buffers.len() == 1 {
            for i in 0..n {
                state.left[i] = f32::midpoint(state.left[i], state.right[i]);
            }
            // SAFETY: ASIO driver guarantees `out_buffers[0][buf_idx]` holds `total` samples.
            unsafe {
                write_asio_samples(
                    state.out_buffers[0][buf_idx],
                    state.out_types[0],
                    offset,
                    &state.left[..n],
                );
            }
        } else if state.out_buffers.len() >= 2 {
            let pair = state.meters.output_pair.load(Ordering::Relaxed) as usize;
            let max_pair = (state.out_buffers.len() / 2).saturating_sub(1);
            let left_ch = pair.min(max_pair) * 2;
            let right_ch = left_ch + 1;
            for (ch, out_buf) in state.out_buffers.iter().enumerate() {
                // SAFETY: ASIO driver guarantees each `out_buf[buf_idx]` holds `total` samples.
                unsafe {
                    if ch == left_ch {
                        write_asio_samples(
                            out_buf[buf_idx],
                            state.out_types[ch],
                            offset,
                            &state.left[..n],
                        );
                    } else if ch == right_ch {
                        write_asio_samples(
                            out_buf[buf_idx],
                            state.out_types[ch],
                            offset,
                            &state.right[..n],
                        );
                    } else {
                        zero_asio_samples(out_buf[buf_idx], state.out_types[ch], offset, n);
                    }
                }
            }
        }
        offset += n;
    }

    let prev = f32::from_bits(state.meters.input_peak_bits.load(Ordering::Relaxed));
    if peak > prev {
        state
            .meters
            .input_peak_bits
            .store(peak.to_bits(), Ordering::Relaxed);
    }

    if state.use_output_ready && !state.asio_ptr.is_null() {
        // SAFETY: `ASIOOutputReady` is explicitly allowed from `bufferSwitch` per ASIO 2.3 spec.
        unsafe {
            let vtbl = &*(*state.asio_ptr).vtbl;
            let _ = (vtbl.output_ready)(state.asio_ptr.cast::<c_void>());
        }
    }
}

unsafe extern "C" fn asio_buffer_switch_time_info(
    _params: *mut c_void,
    double_buffer_index: i32,
    direct_process: i32,
) -> *mut c_void {
    // SAFETY: Delegates directly to `asio_buffer_switch` with the same ASIO callback invariants.
    unsafe {
        asio_buffer_switch(double_buffer_index, direct_process);
    }
    ptr::null_mut()
}

const unsafe extern "C" fn asio_sample_rate_did_change(_s_rate: f64) {}

const unsafe extern "C" fn asio_message(
    selector: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    match selector {
        K_ASIO_SELECTOR_SUPPORTED => match value {
            K_ASIO_ENGINE_VERSION
            | K_ASIO_RESET_REQUEST
            | K_ASIO_BUFFER_SIZE_CHANGE
            | K_ASIO_RESYNC_REQUEST
            | K_ASIO_LATENCIES_CHANGED
            | K_ASIO_SUPPORTS_TIME_INFO => 1,
            _ => 0,
        },
        K_ASIO_ENGINE_VERSION => 2,
        K_ASIO_SUPPORTS_TIME_INFO
        | K_ASIO_RESET_REQUEST
        | K_ASIO_RESYNC_REQUEST
        | K_ASIO_LATENCIES_CHANGED => 1,
        _ => 0,
    }
}

fn retire(tx: &Sender<Garbage>, item: Garbage) {
    if let Err(TrySendError::Full(item) | TrySendError::Disconnected(item)) = tx.try_send(item) {
        #[expect(
            clippy::mem_forget,
            reason = "Intentional leak on full garbage queue to avoid freeing memory on the real-time audio thread"
        )]
        std::mem::forget(item);
    }
}

unsafe fn read_asio_samples(
    src: *mut c_void,
    sample_type: i32,
    offset: usize,
    dst: &mut [f32],
) -> f32 {
    if src.is_null() {
        dst.fill(0.0);
        return 0.0;
    }
    let mut peak = 0.0f32;
    match sample_type {
        ASIOST_INT32_LSB => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `i32` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<i32>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = (f64::from(v) / 2_147_483_648.0) as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_INT32_LSB24 => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `i32` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<i32>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = (f64::from(v) / 8_388_608.0) as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_INT32_LSB20 => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `i32` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<i32>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = (f64::from(v) / 524_288.0) as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_INT32_LSB18 => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `i32` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<i32>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = (f64::from(v) / 131_072.0) as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_INT32_LSB16 => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `i32` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<i32>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = (f64::from(v) / 32_768.0) as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_INT24_LSB => {
            // SAFETY: Caller guarantees `src` has at least `(offset + dst.len()) * 3` bytes.
            let s = unsafe {
                std::slice::from_raw_parts(src.cast::<u8>().add(offset * 3), dst.len() * 3)
            };
            for (d, b) in dst.iter_mut().zip(s.as_chunks::<3>().0) {
                let raw =
                    (i32::from(b[0]) << 8) | (i32::from(b[1]) << 16) | (i32::from(b[2]) << 24);
                let x = (f64::from(raw) / 2_147_483_648.0) as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_INT16_LSB => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `i16` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<i16>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = f32::from(v) / 32_768.0;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        ASIOST_FLOAT32_LSB => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `f32` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<f32>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                peak = peak.max(v.abs());
                *d = v;
            }
        }
        ASIOST_FLOAT64_LSB => {
            // SAFETY: Caller guarantees `src` has at least `offset + dst.len()` `f64` samples.
            let s = unsafe { std::slice::from_raw_parts(src.cast::<f64>().add(offset), dst.len()) };
            for (d, &v) in dst.iter_mut().zip(s) {
                let x = v as f32;
                peak = peak.max(x.abs());
                *d = x;
            }
        }
        _ => dst.fill(0.0),
    }
    peak
}

unsafe fn write_asio_samples(dst: *mut c_void, sample_type: i32, offset: usize, src: &[f32]) {
    if dst.is_null() {
        return;
    }
    match sample_type {
        ASIOST_INT32_LSB => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `i32`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<i32>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = (f64::from(v.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32;
            }
        }
        ASIOST_INT32_LSB24 => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `i32`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<i32>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = (f64::from(v.clamp(-1.0, 1.0)) * 8_388_607.0).round() as i32;
            }
        }
        ASIOST_INT32_LSB20 => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `i32`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<i32>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = (f64::from(v.clamp(-1.0, 1.0)) * 524_287.0).round() as i32;
            }
        }
        ASIOST_INT32_LSB18 => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `i32`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<i32>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = (f64::from(v.clamp(-1.0, 1.0)) * 131_071.0).round() as i32;
            }
        }
        ASIOST_INT32_LSB16 => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `i32`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<i32>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = (f64::from(v.clamp(-1.0, 1.0)) * 32_767.0).round() as i32;
            }
        }
        ASIOST_INT24_LSB => {
            // SAFETY: Caller guarantees `dst` has at least `(offset + src.len()) * 3` writable bytes.
            let d = unsafe {
                std::slice::from_raw_parts_mut(dst.cast::<u8>().add(offset * 3), src.len() * 3)
            };
            for (o, &v) in d.as_chunks_mut::<3>().0.iter_mut().zip(src) {
                let s = (v.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                let b = s.to_le_bytes();
                o[0] = b[0];
                o[1] = b[1];
                o[2] = b[2];
            }
        }
        ASIOST_INT16_LSB => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `i16`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<i16>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = (v.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            }
        }
        ASIOST_FLOAT32_LSB => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `f32`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<f32>().add(offset), src.len()) };
            d.copy_from_slice(src);
        }
        ASIOST_FLOAT64_LSB => {
            // SAFETY: Caller guarantees `dst` has at least `offset + src.len()` writable `f64`s.
            let d =
                unsafe { std::slice::from_raw_parts_mut(dst.cast::<f64>().add(offset), src.len()) };
            for (o, &v) in d.iter_mut().zip(src) {
                *o = f64::from(v);
            }
        }
        _ => {}
    }
}

const unsafe fn zero_asio_samples(dst: *mut c_void, sample_type: i32, offset: usize, len: usize) {
    if dst.is_null() {
        return;
    }
    let bytes_per_sample = match sample_type {
        ASIOST_INT16_LSB => 2,
        ASIOST_INT24_LSB => 3,
        ASIOST_INT32_LSB | ASIOST_INT32_LSB16 | ASIOST_INT32_LSB18 | ASIOST_INT32_LSB20
        | ASIOST_INT32_LSB24 | ASIOST_FLOAT32_LSB => 4,
        ASIOST_FLOAT64_LSB => 8,
        _ => return,
    };
    // SAFETY: Caller guarantees `dst` has at least `(offset + len) * bytes_per_sample` writable bytes.
    unsafe {
        ptr::write_bytes(
            dst.cast::<u8>().add(offset * bytes_per_sample),
            0,
            len * bytes_per_sample,
        );
    }
}

pub struct AsioStream {
    stop_tx: Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for AsioStream {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Attempts to open a native full-duplex ASIO live rig stream.
///
/// Prefers an ASIO driver matching `cfg.input_device` (or the first connected hardware interface
/// ASIO driver), switches to 48 kHz when supported to eliminate NAM resampling latency, and runs
/// with zero ring-buffer cushion directly inside `bufferSwitch`.
pub(super) fn try_open_asio_rig_stream(
    cfg: &LiveRigStartConfig,
    explicit_driver_name: Option<&str>,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
) -> Result<(AsioStream, LiveRigStatus, Sender<RigCommand>), String> {
    let installed = list_asio_drivers();
    let candidates: Vec<AsioDriverEntry> = if let Some(exact) = explicit_driver_name {
        installed.into_iter().filter(|d| d.name == exact).collect()
    } else {
        rank_asio_drivers(&installed, cfg.input_device.as_deref())
            .into_iter()
            .cloned()
            .collect()
    };
    if candidates.is_empty() {
        return Err(explicit_driver_name.map_or_else(
            || "No matching ASIO driver installed.".into(),
            |name| format!("ASIO driver '{name}' is not installed."),
        ));
    }

    let (ready_tx, ready_rx) = bounded::<Result<(LiveRigStatus, Sender<RigCommand>), String>>(1);
    let (stop_tx, stop_rx) = bounded::<()>(1);
    let cfg_owned = cfg.clone();
    let meters_owned = Arc::clone(meters);

    let thread = thread::Builder::new()
        .name("gt_asio_rig_sta".into())
        .spawn(move || {
            run_asio_sta_thread(
                &candidates,
                &cfg_owned,
                &meters_owned,
                garbage_tx,
                &ready_tx,
                &stop_rx,
            );
        })
        .map_err(|e| format!("Could not spawn ASIO STA thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok((status, rig_tx))) => Ok((
            AsioStream {
                stop_tx,
                thread: Some(thread),
            },
            status,
            rig_tx,
        )),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err("ASIO thread exited before initializing.".into())
        }
    }
}

fn open_first_connected_asio(candidates: &[AsioDriverEntry]) -> Result<(String, IAsio), String> {
    let mut last_err = String::from("No connected ASIO hardware found.");
    for drv in candidates {
        let clsid_w: Vec<u16> = drv.clsid.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `clsid_w` is NUL-terminated UTF-16.
        let clsid = match unsafe { CLSIDFromString(PCWSTR(clsid_w.as_ptr())) } {
            Ok(g) => g,
            Err(e) => {
                last_err = format!("{}: invalid CLSID ({e})", drv.name);
                continue;
            }
        };
        let asio = match IAsio::create(&clsid) {
            Ok(a) => a,
            Err(e) => {
                last_err = format!("{}: {e}", drv.name);
                continue;
            }
        };
        if !asio.init() {
            let msg = asio.error_message();
            last_err = format!(
                "{}: {}",
                drv.name,
                if msg.is_empty() {
                    "device not connected"
                } else {
                    &msg
                }
            );
            continue;
        }
        return Ok((drv.name.clone(), asio));
    }
    Err(last_err)
}

struct PreparedAsioChannels {
    buf_infos: Vec<AsioBufferInfo>,
    in_types: Vec<i32>,
    out_types: Vec<i32>,
    in_names: Vec<String>,
    out_names: Vec<String>,
    open_in: usize,
    open_out: usize,
}

fn prepare_asio_channels(
    asio: &IAsio,
    drv_name: &str,
    num_in: i32,
    num_out: i32,
) -> Result<PreparedAsioChannels, String> {
    let open_in = (num_in as usize).min(8);
    let open_out = (num_out as usize).min(8);
    let mut buf_infos = Vec::with_capacity(open_in + open_out);
    let mut in_types = Vec::with_capacity(open_in);
    let mut out_types = Vec::with_capacity(open_out);
    let mut in_names = Vec::with_capacity(open_in);
    let mut out_names = Vec::with_capacity(open_out);

    for ch in 0..open_in {
        let ch_i = i32::try_from(ch).unwrap_or(i32::MAX);
        let info = asio
            .get_channel_info(ch_i, true)
            .map_err(|e| format!("{drv_name}: getChannelInfo(in {ch}) failed ({e})"))?;
        in_types.push(info.sample_type);
        // SAFETY: ASIO fills `info.name` with a NUL-terminated ASCII string.
        let ch_name = unsafe { CStr::from_ptr(info.name.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        in_names.push(if ch_name.is_empty() {
            format!("Ch {}", ch + 1)
        } else {
            ch_name
        });
        buf_infos.push(AsioBufferInfo {
            is_input: 1,
            channel_num: ch_i,
            buffers: [ptr::null_mut(); 2],
        });
    }
    for ch in 0..open_out {
        let ch_i = i32::try_from(ch).unwrap_or(i32::MAX);
        let info = asio
            .get_channel_info(ch_i, false)
            .map_err(|e| format!("{drv_name}: getChannelInfo(out {ch}) failed ({e})"))?;
        out_types.push(info.sample_type);
        // SAFETY: ASIO fills `info.name` with a NUL-terminated ASCII string.
        let ch_name = unsafe { CStr::from_ptr(info.name.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        out_names.push(if ch_name.is_empty() {
            format!("Out {}", ch + 1)
        } else {
            ch_name
        });
        buf_infos.push(AsioBufferInfo {
            is_input: 0,
            channel_num: ch_i,
            buffers: [ptr::null_mut(); 2],
        });
    }

    Ok(PreparedAsioChannels {
        buf_infos,
        in_types,
        out_types,
        in_names,
        out_names,
        open_in,
        open_out,
    })
}

fn run_asio_session(
    candidates: &[AsioDriverEntry],
    cfg: &LiveRigStartConfig,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
    ready_tx: &Sender<Result<(LiveRigStatus, Sender<RigCommand>), String>>,
    stop_rx: &Receiver<()>,
) -> Result<(), String> {
    let (drv_name, asio) = open_first_connected_asio(candidates)?;

    // Switch to 48 kHz whenever the driver supports it so bundled 48 kHz NAM captures run
    // with zero resampling latency (0.0 ms).
    if asio.can_sample_rate(48_000.0) {
        let current = asio.get_sample_rate().unwrap_or(0.0);
        if (current - 48_000.0).abs() > 1.0 {
            let _ = asio.set_sample_rate(48_000.0);
        }
    }
    let sr = asio.get_sample_rate().unwrap_or(48_000.0).round() as u32;
    if sr < 8_000 {
        return Err(format!("{drv_name}: invalid sample rate {sr}"));
    }

    let (num_in, num_out) = asio
        .get_channels()
        .map_err(|e| format!("{drv_name}: getChannels failed ({e})"))?;
    if num_in <= 0 || num_out <= 0 {
        return Err(format!(
            "{drv_name}: needs input & output channels (got {num_in}/{num_out})"
        ));
    }

    let (min_buf, max_buf, pref_buf, gran) = asio
        .get_buffer_size()
        .map_err(|e| format!("{drv_name}: getBufferSize failed ({e})"))?;
    let buffer_frames = snap_asio_buffer(cfg.buffer_frames, min_buf, max_buf, pref_buf, gran);

    let mut ch = prepare_asio_channels(&asio, &drv_name, num_in, num_out)?;
    let callbacks = AsioCallbacks {
        buffer_switch: asio_buffer_switch,
        sample_rate_did_change: asio_sample_rate_did_change,
        asio_message,
        buffer_switch_time_info: asio_buffer_switch_time_info,
    };
    let buffer_frames_i = buffer_frames.cast_signed();
    asio.create_buffers(&mut ch.buf_infos, buffer_frames_i, &callbacks)
        .map_err(|e| format!("{drv_name}: createBuffers({buffer_frames}) failed ({e})"))?;

    let (in_lat, out_lat) = asio
        .get_latencies()
        .unwrap_or((buffer_frames_i, buffer_frames_i));
    let hardware_latency_ms =
        ((f64::from(in_lat.max(0) + out_lat.max(0)) / f64::from(sr)) * 1000.0 * 100.0).round()
            / 100.0;
    let use_output_ready = asio.output_ready();

    meters.underruns.store(0, Ordering::Relaxed);
    meters.buffer_frames.store(buffer_frames, Ordering::Relaxed);
    meters
        .observed_in_frames
        .store(buffer_frames, Ordering::Relaxed);
    meters.cushion_frames.store(0, Ordering::Relaxed);
    meters.input_peak_bits.store(0, Ordering::Relaxed);
    meters.output_open.store(false, Ordering::Relaxed);
    meters.input_gate_clamping.store(false, Ordering::Relaxed);
    meters.model_loaded.store(false, Ordering::Relaxed);
    meters
        .input_channel
        .store(cfg.input_channel, Ordering::Relaxed);
    meters.output_pair.store(cfg.output_pair, Ordering::Relaxed);

    let (rig_tx, rig_rx) = bounded::<RigCommand>(32);
    let in_buffers: Vec<[*mut c_void; 2]> = ch.buf_infos[..ch.open_in]
        .iter()
        .map(|b| b.buffers)
        .collect();
    let out_buffers: Vec<[*mut c_void; 2]> = ch.buf_infos[ch.open_in..]
        .iter()
        .map(|b| b.buffers)
        .collect();

    let state = Box::new(AsioCallbackState {
        chain: RigChain::new(sr as f32),
        rig_rx,
        garbage_tx,
        meters: Arc::clone(meters),
        in_buffers,
        in_types: ch.in_types,
        out_buffers,
        out_types: ch.out_types,
        buffer_frames: buffer_frames as usize,
        left: vec![0.0; MAX_BLOCK],
        right: vec![0.0; MAX_BLOCK],
        asio_ptr: asio.ptr,
        use_output_ready,
        stopped: AtomicBool::new(false),
    });
    let state_ptr = Box::into_raw(state);
    ACTIVE_STATE.store(state_ptr, Ordering::Release);

    let start_res = asio.start();
    if start_res != ASE_OK {
        ACTIVE_STATE.store(ptr::null_mut(), Ordering::Release);
        asio.dispose_buffers();
        // SAFETY: Driver never started; `state_ptr` is no longer reachable and owned exclusively here.
        unsafe {
            drop(Box::from_raw(state_ptr));
        }
        return Err(format!("{drv_name}: ASIOStart failed ({start_res})"));
    }

    let display_name = format!("{drv_name} (ASIO)");
    let status = LiveRigStatus {
        running: true,
        driver_id: format!("asio:{drv_name}"),
        input_is_interface: true,
        input_device: Some(display_name.clone()),
        output_device: Some(display_name),
        sample_rate: sr,
        buffer_frames,
        input_channels: ch.open_in as u16,
        input_channel_names: ch.in_names,
        output_channels: ch.open_out as u16,
        output_channel_names: ch.out_names,
        hardware_latency_ms,
        ..LiveRigStatus::default()
    };
    let _ = ready_tx.send(Ok((status, rig_tx)));

    let _ = stop_rx.recv();

    // SAFETY: `state_ptr` is alive until `asio.stop()` and `dispose_buffers()` guarantee no more callbacks.
    unsafe {
        (*state_ptr).stopped.store(true, Ordering::Release);
        let _ = asio.stop();
        ACTIVE_STATE.store(ptr::null_mut(), Ordering::Release);
        asio.dispose_buffers();
        drop(Box::from_raw(state_ptr));
    }
    Ok(())
}

fn run_asio_sta_thread(
    candidates: &[AsioDriverEntry],
    cfg: &LiveRigStartConfig,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
    ready_tx: &Sender<Result<(LiveRigStatus, Sender<RigCommand>), String>>,
    stop_rx: &Receiver<()>,
) {
    // SAFETY: Initializes COM STA on this dedicated ASIO thread.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_uninit = hr == S_OK || hr == S_FALSE;
    if !need_uninit && hr != RPC_E_CHANGED_MODE {
        let _ = ready_tx.send(Err(format!("ASIO STA COM init failed: {hr:?}")));
        return;
    }

    if let Err(err) = run_asio_session(candidates, cfg, meters, garbage_tx, ready_tx, stop_rx) {
        let _ = ready_tx.send(Err(err));
    }

    if need_uninit {
        // SAFETY: Balances `CoInitializeEx` after all COM objects in `run_asio_session` have dropped.
        unsafe {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_asio_buffer_sizes_for_fixed_pow2_and_step_drivers() {
        assert_eq!(snap_asio_buffer(64, 128, 128, 128, 0), 128);
        assert_eq!(snap_asio_buffer(8, 8, 2048, 32, -1), 8);
        assert_eq!(snap_asio_buffer(16, 8, 2048, 32, -1), 16);
        assert_eq!(snap_asio_buffer(32, 8, 2048, 32, -1), 32);
        assert_eq!(snap_asio_buffer(64, 32, 2048, 256, -1), 64);
        assert_eq!(snap_asio_buffer(100, 32, 2048, 256, -1), 128);
        assert_eq!(snap_asio_buffer(64, 48, 512, 128, 16), 64);
        assert_eq!(snap_asio_buffer(70, 48, 512, 128, 16), 64);
        assert_eq!(snap_asio_buffer(75, 48, 512, 128, 16), 80);
    }

    #[test]
    fn ranks_matching_hardware_asio_driver_above_generic_wrappers() {
        let drivers = vec![
            AsioDriverEntry {
                name: "ASIO4ALL v2".into(),
                clsid: "{1}".into(),
            },
            AsioDriverEntry {
                name: "Realtek ASIO".into(),
                clsid: "{2}".into(),
            },
            AsioDriverEntry {
                name: "Universal Audio Volt".into(),
                clsid: "{3}".into(),
            },
            AsioDriverEntry {
                name: "FM9 USB Audio Device".into(),
                clsid: "{4}".into(),
            },
        ];
        let ranked = rank_asio_drivers(&drivers, Some("INPUT (2- Volt 1)"));
        assert_eq!(ranked[0].name, "Universal Audio Volt");
        assert!(ranked.iter().all(|d| d.name != "ASIO4ALL v2"));
        assert!(ranked.iter().all(|d| d.name != "Realtek ASIO"));
    }

    #[test]
    #[ignore = "Hardware diagnostic requiring Universal Audio Volt ASIO driver"]
    fn inspect_asio_on_real_volt() {
        let drivers = list_asio_drivers();
        println!("Installed ASIO drivers ({}):", drivers.len());
        for d in &drivers {
            println!("  - {} ({})", d.name, d.clsid);
        }
        // SAFETY: Test-only STA COM initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if let Some(volt) = drivers.iter().find(|d| d.name.contains("Volt")) {
            let clsid_w: Vec<u16> = volt
                .clsid
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: `clsid_w` is NUL-terminated UTF-16.
            let clsid = unsafe { CLSIDFromString(PCWSTR(clsid_w.as_ptr())) }.unwrap();
            let asio = IAsio::create(&clsid).unwrap();
            assert!(asio.init());
            let (min, max, pref, gran) = asio.get_buffer_size().unwrap();
            let sr = asio.get_sample_rate().unwrap();
            println!(
                "Volt ASIO @ {sr} Hz: min={min}, max={max}, preferred={pref}, granularity={gran}"
            );
            drop(asio);
        }
        if hr == S_OK || hr == S_FALSE {
            // SAFETY: Balances `CoInitializeEx` above.
            unsafe {
                CoUninitialize();
            }
        }
    }
}
