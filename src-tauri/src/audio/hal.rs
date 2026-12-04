use serde::Serialize;

/// Returns the active OS native audio driver name (CoreAudio / WASAPI / ALSA).
pub const fn native_driver_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "CoreAudio"
    }
    #[cfg(target_os = "windows")]
    {
        "WASAPI"
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        "ALSA"
    }
}

/// Hardware audio latency telemetry queried from the OS driver (CoreAudio HAL on macOS,
/// buffer-based estimates on Windows WASAPI and Linux ALSA).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HalLatencyReport {
    pub driver_backend: String,
    pub sample_rate: u32,
    pub buffer_frames: u32,
    pub buffer_ms: f64,
    pub input_device_name: String,
    pub output_device_name: String,
    pub input_channels: u16,
    pub output_channels: u16,
    pub input_device_latency_frames: u32,
    pub input_stream_latency_frames: u32,
    pub input_safety_offset_frames: u32,
    pub output_device_latency_frames: u32,
    pub output_stream_latency_frames: u32,
    pub output_safety_offset_frames: u32,
    pub input_total_ms: f64,
    pub output_total_ms: f64,
    pub round_trip_hardware_ms: f64,
}

#[cfg(target_os = "macos")]
mod macos_hal {
    use coreaudio_sys::{
        AudioDeviceID, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
        AudioObjectPropertyAddress, AudioObjectPropertyScope, CFRelease, CFStringGetCString,
        CFStringRef, kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceNameCFString,
        kAudioDevicePropertyLatency, kAudioDevicePropertyNominalSampleRate,
        kAudioDevicePropertySafetyOffset, kAudioDevicePropertyStreams,
        kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMaster,
        kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
        kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject, kAudioStreamPropertyLatency,
        kCFStringEncodingUTF8,
    };
    use std::ffi::CStr;
    use std::mem::size_of;
    use std::ptr::null;

    fn get_u32_prop(
        object_id: AudioObjectID,
        selector: u32,
        scope: AudioObjectPropertyScope,
    ) -> u32 {
        let addr = AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMaster,
        };
        let mut val: u32 = 0;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: `addr`, `size`, and `val` are valid stack-allocated CoreAudio property descriptors/outputs.
        let status = unsafe {
            AudioObjectGetPropertyData(
                object_id,
                &raw const addr,
                0,
                null(),
                &raw mut size,
                (&raw mut val).cast(),
            )
        };
        if status == 0 { val } else { 0 }
    }

    fn get_device_name(device_id: AudioDeviceID) -> Option<String> {
        let addr = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyDeviceNameCFString,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMaster,
        };
        let mut cf_str: CFStringRef = std::ptr::null();
        let mut size = size_of::<CFStringRef>() as u32;
        // SAFETY: `addr`, `size`, and `cf_str` are valid stack-allocated CoreAudio property descriptors/outputs.
        let status = unsafe {
            AudioObjectGetPropertyData(
                device_id,
                &raw const addr,
                0,
                null(),
                &raw mut size,
                (&raw mut cf_str).cast(),
            )
        };
        if status != 0 || cf_str.is_null() {
            return None;
        }
        let mut buf = [0i8; 256];
        // SAFETY: `cf_str` is non-null and `buf` is a 256-byte writable buffer.
        let ok =
            unsafe { CFStringGetCString(cf_str, buf.as_mut_ptr(), 256, kCFStringEncodingUTF8) };
        // SAFETY: CoreAudio returned an owned CFStringRef that must be released once.
        unsafe { CFRelease(cf_str.cast()) };
        if ok == 0 {
            return None;
        }
        // SAFETY: `CFStringGetCString` succeeded and null-terminated `buf`.
        let cstr = unsafe { CStr::from_ptr(buf.as_ptr()) };
        cstr.to_str().ok().map(ToString::to_string)
    }

    /// The rate the device is currently clocked at (what Audio MIDI Setup / Focusrite Control show).
    pub fn nominal_sample_rate(device_name: &str) -> Option<f64> {
        let device_id = find_device_id_by_name(device_name)?;
        let addr = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyNominalSampleRate,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMaster,
        };
        let mut rate: f64 = 0.0;
        let mut size = size_of::<f64>() as u32;
        // SAFETY: `addr`, `size`, and `rate` are valid stack-allocated CoreAudio descriptors/outputs.
        let status = unsafe {
            AudioObjectGetPropertyData(
                device_id,
                &raw const addr,
                0,
                null(),
                &raw mut size,
                (&raw mut rate).cast(),
            )
        };
        (status == 0 && rate > 0.0).then_some(rate)
    }

    fn find_device_id_by_name(target_name: &str) -> Option<AudioDeviceID> {
        let addr = AudioObjectPropertyAddress {
            mSelector: kAudioHardwarePropertyDevices,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMaster,
        };
        let mut size: u32 = 0;
        // SAFETY: `addr` and `size` are valid stack-allocated CoreAudio descriptors/outputs.
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                kAudioObjectSystemObject,
                &raw const addr,
                0,
                null(),
                &raw mut size,
            )
        };
        if status != 0 || size == 0 {
            return None;
        }
        let count = (size as usize) / size_of::<AudioDeviceID>();
        let mut devices = vec![0u32; count];
        // SAFETY: `devices` has capacity for `size` bytes as queried above.
        let status = unsafe {
            AudioObjectGetPropertyData(
                kAudioObjectSystemObject,
                &raw const addr,
                0,
                null(),
                &raw mut size,
                devices.as_mut_ptr().cast(),
            )
        };
        if status != 0 {
            return None;
        }
        devices
            .into_iter()
            .find(|&id| get_device_name(id).as_deref() == Some(target_name))
    }

    fn get_first_stream_latency(device_id: AudioDeviceID, scope: AudioObjectPropertyScope) -> u32 {
        let addr = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyStreams,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMaster,
        };
        let mut size: u32 = 0;
        // SAFETY: `addr` and `size` are valid stack-allocated CoreAudio descriptors/outputs.
        let status = unsafe {
            AudioObjectGetPropertyDataSize(device_id, &raw const addr, 0, null(), &raw mut size)
        };
        if status != 0 || size < size_of::<AudioObjectID>() as u32 {
            return 0;
        }
        let count = (size as usize) / size_of::<AudioObjectID>();
        let mut streams = vec![0u32; count];
        // SAFETY: `streams` has capacity for `size` bytes as queried above.
        let status = unsafe {
            AudioObjectGetPropertyData(
                device_id,
                &raw const addr,
                0,
                null(),
                &raw mut size,
                streams.as_mut_ptr().cast(),
            )
        };
        if status != 0 || streams.is_empty() {
            return 0;
        }
        get_u32_prop(streams[0], kAudioStreamPropertyLatency, scope)
    }

    pub fn query_device_scope(
        device_name: &str,
        is_input: bool,
        fallback_buffer: u32,
    ) -> (u32, u32, u32, u32) {
        let Some(dev_id) = find_device_id_by_name(device_name) else {
            return (fallback_buffer, 0, 0, 0);
        };
        let scope = if is_input {
            kAudioObjectPropertyScopeInput
        } else {
            kAudioObjectPropertyScopeOutput
        };
        let buffer = get_u32_prop(dev_id, kAudioDevicePropertyBufferFrameSize, scope);
        let dev_lat = get_u32_prop(dev_id, kAudioDevicePropertyLatency, scope);
        let stream_lat = get_first_stream_latency(dev_id, scope);
        let safety = get_u32_prop(dev_id, kAudioDevicePropertySafetyOffset, scope);
        (
            if buffer > 0 { buffer } else { fallback_buffer },
            dev_lat,
            stream_lat,
            safety,
        )
    }
}

/// The device's current hardware sample rate, when the platform can report it (macOS).
/// Opening a stream at any other rate makes CoreAudio re-clock the device for every app.
#[allow(clippy::missing_const_for_fn)]
pub fn device_nominal_sample_rate(device_name: &str) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        macos_hal::nominal_sample_rate(device_name).map(|r| r.round() as u32)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device_name;
        None
    }
}

/// Queries CoreAudio HAL hardware latency & safety offsets for input and output devices.
pub fn query_hal_latency(
    input_device_name: &str,
    output_device_name: &str,
    sample_rate: u32,
    requested_buffer_frames: u32,
    input_channels: u16,
    output_channels: u16,
) -> HalLatencyReport {
    #[cfg(target_os = "macos")]
    let (in_buf, in_dev, in_stream, in_safety) =
        macos_hal::query_device_scope(input_device_name, true, requested_buffer_frames);
    #[cfg(target_os = "macos")]
    let (out_buf, out_dev, out_stream, out_safety) =
        macos_hal::query_device_scope(output_device_name, false, requested_buffer_frames);

    #[cfg(not(target_os = "macos"))]
    let (in_buf, in_dev, in_stream, in_safety) = (requested_buffer_frames, 0, 0, 0);
    #[cfg(not(target_os = "macos"))]
    let (out_buf, out_dev, out_stream, out_safety) = (requested_buffer_frames, 0, 0, 0);

    let sr = f64::from(sample_rate.max(1));
    let buffer_frames = in_buf.max(out_buf).max(requested_buffer_frames);
    let buffer_ms = round2((f64::from(buffer_frames) / sr) * 1000.0);

    let in_total_frames = in_buf + in_dev + in_stream + in_safety;
    let out_total_frames = out_buf + out_dev + out_stream + out_safety;
    let input_total_ms = round2((f64::from(in_total_frames) / sr) * 1000.0);
    let output_total_ms = round2((f64::from(out_total_frames) / sr) * 1000.0);
    let round_trip_hardware_ms = round2(input_total_ms + output_total_ms);

    HalLatencyReport {
        driver_backend: native_driver_name().to_string(),
        sample_rate,
        buffer_frames,
        buffer_ms,
        input_device_name: input_device_name.to_string(),
        output_device_name: output_device_name.to_string(),
        input_channels,
        output_channels,
        input_device_latency_frames: in_dev,
        input_stream_latency_frames: in_stream,
        input_safety_offset_frames: in_safety,
        output_device_latency_frames: out_dev,
        output_stream_latency_frames: out_stream,
        output_safety_offset_frames: out_safety,
        input_total_ms,
        output_total_ms,
        round_trip_hardware_ms,
    }
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}
