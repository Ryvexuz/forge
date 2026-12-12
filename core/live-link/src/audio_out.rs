//! Shared zero-dependency Win32 `winmm` (`waveOut`) streaming PCM16 audio output (`core/live-link`, Nodes 1.10, 4.1, 4.7).
//!
//! On Windows, opens the default multimedia waveform device using 4 heap-stable PCM16 buffers.
//! On non-Windows hosts or headless CI runners without an audio endpoint, degrades gracefully
//! without panicking or pulling external Cargo dependencies.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioStreamSpec {
    pub sample_rate: u32,
    pub channels: u16,
}

fn validate_stream_spec(sample_rate: u32, channels: u16) -> Result<AudioStreamSpec, String> {
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(format!(
            "invalid PCM sample_rate {sample_rate}: expected 8000..=192000"
        ));
    }
    if !(1..=2).contains(&channels) {
        return Err(format!(
            "invalid PCM channel count {channels}: expected 1 or 2"
        ));
    }
    Ok(AudioStreamSpec {
        sample_rate,
        channels,
    })
}

#[cfg(windows)]
mod imp {
    use super::AudioStreamSpec;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    type HWaveOut = isize;
    type MmResult = u32;

    const MMSYSERR_NOERROR: MmResult = 0;
    const WAVE_MAPPER: u32 = u32::MAX;
    const WAVE_FORMAT_PCM: u16 = 1;
    const CALLBACK_NULL: u32 = 0;
    const WHDR_DONE: u32 = 0x0000_0001;
    const WHDR_PREPARED: u32 = 0x0000_0002;
    const SLOT_COUNT: usize = 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WaveFormatEx {
        w_format_tag: u16,
        n_channels: u16,
        n_samples_per_sec: u32,
        n_avg_bytes_per_sec: u32,
        n_block_align: u16,
        w_bits_per_sample: u16,
        cb_size: u16,
    }

    #[repr(C)]
    struct WaveHdr {
        lp_data: *mut u8,
        dw_buffer_length: u32,
        dw_bytes_recorded: u32,
        dw_user: usize,
        dw_flags: u32,
        dw_loops: u32,
        lp_next: *mut WaveHdr,
        reserved: usize,
    }

    impl Default for WaveHdr {
        fn default() -> Self {
            Self {
                lp_data: null_mut(),
                dw_buffer_length: 0,
                dw_bytes_recorded: 0,
                dw_user: 0,
                dw_flags: 0,
                dw_loops: 0,
                lp_next: null_mut(),
                reserved: 0,
            }
        }
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn waveOutOpen(
            phwo: *mut HWaveOut,
            u_device_id: u32,
            pwfx: *const WaveFormatEx,
            dw_callback: usize,
            dw_instance: usize,
            fdw_open: u32,
        ) -> MmResult;
        fn waveOutPrepareHeader(hwo: HWaveOut, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveOutUnprepareHeader(hwo: HWaveOut, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveOutWrite(hwo: HWaveOut, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveOutReset(hwo: HWaveOut) -> MmResult;
        fn waveOutClose(hwo: HWaveOut) -> MmResult;
    }

    struct AudioSlot {
        hdr: Box<WaveHdr>,
        pcm: Vec<i16>,
        prepared: bool,
    }

    impl AudioSlot {
        fn new() -> Self {
            Self {
                hdr: Box::new(WaveHdr::default()),
                pcm: Vec::new(),
                prepared: false,
            }
        }
    }

    pub struct PlatformAudioOut {
        handle: HWaveOut,
        spec: AudioStreamSpec,
        slots: Vec<AudioSlot>,
        next_slot: usize,
        frames_submitted: u64,
    }

    impl PlatformAudioOut {
        pub fn try_open(spec: AudioStreamSpec) -> Result<Self, String> {
            let block_align = spec.channels * 2;
            let avg_bytes_per_sec = spec.sample_rate * u32::from(block_align);
            let wfx = WaveFormatEx {
                w_format_tag: WAVE_FORMAT_PCM,
                n_channels: spec.channels,
                n_samples_per_sec: spec.sample_rate,
                n_avg_bytes_per_sec: avg_bytes_per_sec,
                n_block_align: block_align,
                w_bits_per_sample: 16,
                cb_size: 0,
            };

            let mut handle: HWaveOut = 0;
            // SAFETY: `wfx` is initialized for PCM16 and `&mut handle` is a valid out-pointer for `waveOutOpen`.
            let mm = unsafe {
                waveOutOpen(
                    &mut handle,
                    WAVE_MAPPER,
                    &wfx,
                    0,
                    null::<c_void>() as usize,
                    CALLBACK_NULL,
                )
            };
            if mm != MMSYSERR_NOERROR || handle == 0 {
                return Err(format!("waveOutOpen failed with code {mm}"));
            }

            let mut slots = Vec::with_capacity(SLOT_COUNT);
            for _ in 0..SLOT_COUNT {
                slots.push(AudioSlot::new());
            }

            Ok(Self {
                handle,
                spec,
                slots,
                next_slot: 0,
                frames_submitted: 0,
            })
        }

        pub fn flush_finished(&mut self) {
            let hdr_size = size_of::<WaveHdr>() as u32;
            for slot in &mut self.slots {
                if slot.prepared && (slot.hdr.dw_flags & WHDR_DONE) != 0 {
                    // SAFETY: `self.handle` is an open `HWaveOut` and `slot.hdr` is a prepared `WaveHdr` of size `hdr_size`.
                    unsafe {
                        let _ = waveOutUnprepareHeader(
                            self.handle,
                            slot.hdr.as_mut(),
                            hdr_size,
                        );
                    }
                    slot.prepared = false;
                }
            }
        }

        pub fn write_pcm16(&mut self, samples: &[i16]) -> bool {
            if samples.is_empty() {
                return true;
            }
            self.flush_finished();

            // Select an idle/unprepared slot starting from `next_slot`.
            let mut chosen: Option<usize> = None;
            for offset in 0..self.slots.len() {
                let idx = (self.next_slot + offset) % self.slots.len();
                let slot = &mut self.slots[idx];
                if !slot.prepared {
                    chosen = Some(idx);
                    break;
                }
                if (slot.hdr.dw_flags & WHDR_DONE) != 0
                    || (slot.hdr.dw_flags & WHDR_PREPARED) == 0
                {
                    let hdr_size = size_of::<WaveHdr>() as u32;
                    // SAFETY: `self.handle` is open and `slot.hdr` is a valid `WaveHdr` no longer in active flight (`WHDR_DONE` or unprepared).
                    unsafe {
                        let _ = waveOutUnprepareHeader(
                            self.handle,
                            slot.hdr.as_mut(),
                            hdr_size,
                        );
                    }
                    slot.prepared = false;
                    chosen = Some(idx);
                    break;
                }
            }

            let Some(slot_idx) = chosen else {
                // All slots are actively queued in hardware; drop overflow gracefully.
                return false;
            };

            let byte_len = match samples.len().checked_mul(2) {
                Some(n) if n <= u32::MAX as usize => n as u32,
                _ => return false,
            };

            let slot = &mut self.slots[slot_idx];
            slot.pcm.clear();
            slot.pcm.extend_from_slice(samples);
            *slot.hdr = WaveHdr::default();
            slot.hdr.lp_data = slot.pcm.as_mut_ptr().cast::<u8>();
            slot.hdr.dw_buffer_length = byte_len;

            let hdr_size = size_of::<WaveHdr>() as u32;
            // SAFETY: `self.handle` is open and `slot.hdr` points to `slot.pcm` whose backing buffer stays alive while `slot` is prepared.
            let prep = unsafe {
                waveOutPrepareHeader(self.handle, slot.hdr.as_mut(), hdr_size)
            };
            if prep != MMSYSERR_NOERROR {
                slot.pcm.clear();
                return false;
            }
            slot.prepared = true;

            // SAFETY: `slot.hdr` was just prepared by `waveOutPrepareHeader` and `slot.pcm` remains pinned in `slot`.
            let wr = unsafe { waveOutWrite(self.handle, slot.hdr.as_mut(), hdr_size) };
            if wr != MMSYSERR_NOERROR {
                // SAFETY: `slot.hdr` is still prepared and `waveOutWrite` failed before queuing it.
                unsafe {
                    let _ = waveOutUnprepareHeader(self.handle, slot.hdr.as_mut(), hdr_size);
                }
                slot.prepared = false;
                return false;
            }

            self.next_slot = (slot_idx + 1) % self.slots.len();
            let ch = usize::from(self.spec.channels).max(1);
            self.frames_submitted += (samples.len() / ch) as u64;
            true
        }

        pub fn sample_rate(&self) -> u32 {
            self.spec.sample_rate
        }

        pub fn channels(&self) -> u16 {
            self.spec.channels
        }

        pub fn frames_submitted(&self) -> u64 {
            self.frames_submitted
        }

        pub fn is_active(&self) -> bool {
            self.handle != 0
        }
    }

    impl Drop for PlatformAudioOut {
        fn drop(&mut self) {
            if self.handle != 0 {
                let hdr_size = size_of::<WaveHdr>() as u32;
                // SAFETY: `self.handle` is an open `HWaveOut`; `waveOutReset` stops playback and marks pending buffers done.
                unsafe {
                    let _ = waveOutReset(self.handle);
                }
                for slot in &mut self.slots {
                    if slot.prepared {
                        // SAFETY: `waveOutReset` completed all pending buffers, so unpreparing `slot.hdr` is safe.
                        unsafe {
                            let _ = waveOutUnprepareHeader(
                                self.handle,
                                slot.hdr.as_mut(),
                                hdr_size,
                            );
                        }
                        slot.prepared = false;
                    }
                }
                // SAFETY: All prepared headers have been unprepared and reset; `self.handle` is closed once in `Drop`.
                unsafe {
                    let _ = waveOutClose(self.handle);
                }
                self.handle = 0;
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::AudioStreamSpec;

    pub struct PlatformAudioOut {
        spec: AudioStreamSpec,
        frames_submitted: u64,
    }

    impl PlatformAudioOut {
        pub fn try_open(spec: AudioStreamSpec) -> Result<Self, String> {
            Ok(Self {
                spec,
                frames_submitted: 0,
            })
        }

        pub fn flush_finished(&mut self) {}

        pub fn write_pcm16(&mut self, _samples: &[i16]) -> bool {
            false
        }

        pub fn sample_rate(&self) -> u32 {
            self.spec.sample_rate
        }

        pub fn channels(&self) -> u16 {
            self.spec.channels
        }

        pub fn frames_submitted(&self) -> u64 {
            self.frames_submitted
        }

        pub fn is_active(&self) -> bool {
            false
        }
    }
}

/// Real-time 16-bit PCM audio output stream (`winmm` on Windows, safe silent stub on non-Windows).
pub struct WinmmAudioOut {
    inner: imp::PlatformAudioOut,
}

impl WinmmAudioOut {
    pub fn try_open(sample_rate: u32, channels: u16) -> Result<Self, String> {
        let spec = validate_stream_spec(sample_rate, channels)?;
        let inner = imp::PlatformAudioOut::try_open(spec)?;
        Ok(Self { inner })
    }

    pub fn write_pcm16(&mut self, samples: &[i16]) -> bool {
        self.inner.write_pcm16(samples)
    }

    pub fn flush_finished(&mut self) {
        self.inner.flush_finished();
    }

    pub fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        self.inner.channels()
    }

    pub fn frames_submitted(&self) -> u64 {
        self.inner.frames_submitted()
    }

    pub fn is_active(&self) -> bool {
        self.inner.is_active()
    }
}

#[cfg(test)]
mod tests {
    use super::WinmmAudioOut;

    #[test]
    fn rejects_invalid_sample_rate_and_channels() {
        let err_low = WinmmAudioOut::try_open(4_000, 1).err().unwrap_or_default();
        assert!(err_low.contains("sample_rate"), "got: {err_low}");

        let err_high = WinmmAudioOut::try_open(384_000, 2).err().unwrap_or_default();
        assert!(err_high.contains("sample_rate"), "got: {err_high}");

        let err_ch0 = WinmmAudioOut::try_open(44_100, 0).err().unwrap_or_default();
        assert!(err_ch0.contains("channel"), "got: {err_ch0}");

        let err_ch6 = WinmmAudioOut::try_open(44_100, 6).err().unwrap_or_default();
        assert!(err_ch6.contains("channel"), "got: {err_ch6}");
    }

    #[test]
    fn winmm_open_write_and_drop_is_safe() {
        match WinmmAudioOut::try_open(22_050, 1) {
            Ok(mut ao) => {
                assert_eq!(ao.sample_rate(), 22_050);
                assert_eq!(ao.channels(), 1);
                let quiet = vec![0_i16; 256];
                let ok = ao.write_pcm16(&quiet);
                if cfg!(windows) {
                    assert!(ok, "expected waveOutWrite to accept valid 256-sample PCM16 block");
                    assert!(ao.frames_submitted() >= 256);
                } else {
                    assert!(!ao.is_active());
                }
                ao.flush_finished();
            }
            Err(err) => {
                assert!(!err.is_empty(), "expected descriptive waveOutOpen error");
            }
        }
    }
}
