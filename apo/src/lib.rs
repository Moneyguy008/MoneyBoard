//! MoneyBoard mic hook: a Windows Audio Processing Object (system effect)
//! attached to your real microphone. Every app that records the mic
//! (Discord, OBS, games…) gets the soundboard mixed in, no extra devices.
//!
//! Keep this code boring: it runs inside audiodg.exe on a real-time thread.
#![allow(non_snake_case, clippy::missing_safety_doc)]

mod agg;
mod proto;
mod voice;

use proto::*;
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use windows::core::{implement, IUnknown, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{BOOL, CLASS_E_CLASSNOTAVAILABLE, E_INVALIDARG, E_POINTER, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, S_FALSE, CloseHandle};
use windows::Win32::Media::Audio::Apo::*;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Com::{CoTaskMemAlloc, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE};

/// Diagnostics for setup problems: C:\ProgramData\MoneyBoard\apo.log
/// (never called from the steady-state real-time path).
pub fn log(msg: &str) {
    use std::io::Write;
    let dir = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let path = std::path::Path::new(&dir).join("MoneyBoard").join("apo.log");
    if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "[{t}] pid {} {msg}", std::process::id());
    }
}

// {6D6F6E65-7942-6F61-7264-415030303031}
pub const CLSID_MONEYBOARD_APO: GUID = GUID::from_u128(0x6d6f6e65_7942_6f61_7264_415030303031);

#[derive(Clone, Copy, Default)]
struct Voice {
    seq_seen: u32,
    stop_seen: u32,
    pos: f64,
    len: usize,
    gain: f32,
    active: bool,
}

struct Shm {
    handle: HANDLE,
    view: *mut u8,
}
unsafe impl Send for Shm {}

impl Drop for Shm {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut c_void });
            let _ = CloseHandle(self.handle);
        }
    }
}

fn open_shm() -> Option<Shm> {
    unsafe {
        let name: Vec<u16> = MAP_NAME.encode_utf16().chain(Some(0)).collect();
        // Anyone (incl. the normal-user MoneyBoard app) may read/write it.
        let sddl: Vec<u16> = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;WD)(A;;GA;;;AC)S:(ML;;NW;;;LW)".encode_utf16().chain(Some(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let have_sd = ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None).is_ok();
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: BOOL(0) };
        let size = TOTAL_SIZE as u64;
        let h = CreateFileMappingW(INVALID_HANDLE_VALUE, if have_sd { Some(&sa) } else { None }, PAGE_READWRITE, (size >> 32) as u32, size as u32, PCWSTR(name.as_ptr()))
            .or_else(|_| OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())));
        if have_sd {
            let _ = LocalFree(HLOCAL(sd.0));
        }
        let h = match h {
            Ok(h) => h,
            Err(e) => {
                log(&format!("shared memory create/open FAILED: {e} (sd ok: {have_sd})"));
                return None;
            }
        };
        let v = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, TOTAL_SIZE);
        if v.Value.is_null() {
            log(&format!("MapViewOfFile FAILED: {}", windows::core::Error::from_win32()));
            let _ = CloseHandle(h);
            return None;
        }
        log("shared memory ready");
        let view = v.Value as *mut u8;
        let hdr = &*(view as *const Header);
        if hdr.magic.load(Ordering::Acquire) != MAGIC {
            hdr.master.store(1f32.to_bits(), Ordering::Relaxed);
            hdr.voice_gain.store(1f32.to_bits(), Ordering::Relaxed);
            hdr.magic.store(MAGIC, Ordering::Release);
        }
        hdr.hook_version.fetch_max(HOOK_VERSION, Ordering::AcqRel);
        Some(Shm { handle: h, view })
    }
}

struct State {
    logged_process: bool,
    fx: voice::VoiceFx,
    channels: u32,
    rate: f32,
    shm: Option<Shm>,
    voices: [Voice; SLOTS],
    retry: u32,
}

#[implement(IAudioProcessingObject, IAudioProcessingObjectRT, IAudioProcessingObjectConfiguration, IAudioSystemEffects)]
struct MoneyBoardApo {
    st: Mutex<State>,
}

impl MoneyBoardApo {
    fn new() -> Self {
        Self { st: Mutex::new(State { logged_process: false, fx: voice::VoiceFx::new(48_000.0), channels: 1, rate: 48_000.0, shm: None, voices: [Voice::default(); SLOTS], retry: 0 }) }
    }
}

fn float_format(t: Option<&IAudioMediaType>) -> Option<(u32, f32)> {
    let t = t?;
    unsafe {
        let mut f = UNCOMPRESSEDAUDIOFORMAT::default();
        t.GetUncompressedAudioFormat(&mut f).ok()?;
        if f.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && f.dwBytesPerSampleContainer == 4 {
            Some((f.dwSamplesPerFrame, f.fFramesPerSecond))
        } else {
            None
        }
    }
}

fn sync_voices(st: &mut State) {
    if let Some(shm) = &st.shm {
        let hdr = unsafe { &*(shm.view as *const Header) };
        for (v, s) in st.voices.iter_mut().zip(hdr.slots.iter()) {
            *v = Voice { seq_seen: s.seq.load(Ordering::Acquire), stop_seen: s.stop.load(Ordering::Acquire), ..Default::default() };
        }
    }
}

impl IAudioProcessingObject_Impl for MoneyBoardApo_Impl {
    fn Reset(&self) -> windows::core::Result<()> {
        if let Ok(mut st) = self.st.lock() {
            for v in st.voices.iter_mut() {
                v.active = false;
            }
        }
        Ok(())
    }

    fn GetLatency(&self) -> windows::core::Result<i64> {
        Ok(0)
    }

    fn GetRegistrationProperties(&self) -> windows::core::Result<*mut APO_REG_PROPERTIES> {
        unsafe {
            let p = CoTaskMemAlloc(std::mem::size_of::<APO_REG_PROPERTIES>()) as *mut APO_REG_PROPERTIES;
            if p.is_null() {
                return Err(windows::core::Error::from(E_POINTER));
            }
            std::ptr::write_bytes(p as *mut u8, 0, std::mem::size_of::<APO_REG_PROPERTIES>());
            let r = &mut *p;
            r.clsid = CLSID_MONEYBOARD_APO;
            r.Flags = APO_FLAG(APO_FLAG_INPLACE.0 | APO_FLAG_DEFAULT.0);
            for (i, c) in "MoneyBoard".encode_utf16().enumerate() {
                r.szFriendlyName[i] = c;
            }
            for (i, c) in "MoneyBoard".encode_utf16().enumerate() {
                r.szCopyrightInfo[i] = c;
            }
            r.u32MajorVersion = 1;
            r.u32MinorVersion = 0;
            r.u32MinInputConnections = 1;
            r.u32MaxInputConnections = 1;
            r.u32MinOutputConnections = 1;
            r.u32MaxOutputConnections = 1;
            r.u32MaxInstances = u32::MAX;
            r.u32NumAPOInterfaces = 1;
            r.iidAPOInterfaceList[0] = IAudioProcessingObject::IID;
            Ok(p)
        }
    }

    fn Initialize(&self, cbdatasize: u32, _pbydata: *const u8) -> windows::core::Result<()> {
        log(&format!("Initialize ({cbdatasize} bytes of init data)"));
        Ok(())
    }

    fn IsInputFormatSupported(&self, _opposite: Option<&IAudioMediaType>, requested: Option<&IAudioMediaType>) -> windows::core::Result<IAudioMediaType> {
        log(&format!("IsInputFormatSupported -> {:?}", float_format(requested)));
        match (float_format(requested), requested) {
            (Some(_), Some(r)) => Ok(r.clone()),
            _ => Err(windows::core::Error::from(APOERR_FORMAT_NOT_SUPPORTED)),
        }
    }

    fn IsOutputFormatSupported(&self, _opposite: Option<&IAudioMediaType>, requested: Option<&IAudioMediaType>) -> windows::core::Result<IAudioMediaType> {
        log(&format!("IsOutputFormatSupported -> {:?}", float_format(requested)));
        match (float_format(requested), requested) {
            (Some(_), Some(r)) => Ok(r.clone()),
            _ => Err(windows::core::Error::from(APOERR_FORMAT_NOT_SUPPORTED)),
        }
    }

    fn GetInputChannelCount(&self) -> windows::core::Result<u32> {
        Ok(self.st.lock().map(|s| s.channels).unwrap_or(1))
    }
}

impl IAudioProcessingObjectConfiguration_Impl for MoneyBoardApo_Impl {
    fn LockForProcess(&self, nin: u32, pin: *const *const APO_CONNECTION_DESCRIPTOR, _nout: u32, _pout: *const *const APO_CONNECTION_DESCRIPTOR) -> windows::core::Result<()> {
        if nin < 1 || pin.is_null() {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let (ch, rate) = unsafe {
            let d = &**pin;
            let t: Option<IAudioMediaType> = (*d.pFormat).clone();
            float_format(t.as_ref()).unwrap_or((1, 48_000.0))
        };
        log(&format!("LockForProcess: {ch} ch @ {rate} Hz"));
        let mut st = self.st.lock().map_err(|_| windows::core::Error::from(E_POINTER))?;
        st.channels = ch.max(1);
        st.rate = if rate > 1000.0 { rate } else { 48_000.0 };
        st.fx = voice::VoiceFx::new(st.rate); // allocate here, never on the RT path
        if st.shm.is_none() {
            st.shm = open_shm();
        }
        sync_voices(&mut st);
        Ok(())
    }

    fn UnlockForProcess(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IAudioProcessingObjectRT_Impl for MoneyBoardApo_Impl {
    fn APOProcess(&self, nin: u32, ppin: *const *const APO_CONNECTION_PROPERTY, nout: u32, ppout: *mut *mut APO_CONNECTION_PROPERTY) {
        unsafe {
            if nin < 1 || nout < 1 || ppin.is_null() || ppout.is_null() {
                return;
            }
            let inp = &**ppin;
            let out = &mut **ppout;
            let frames = inp.u32ValidFrameCount;
            out.u32ValidFrameCount = frames;
            let Ok(mut st) = self.st.try_lock() else {
                passthrough(inp, out);
                return;
            };
            if !st.logged_process {
                st.logged_process = true;
                log(&format!("first APOProcess: {frames} frames, flags {:?}, shm {}", inp.u32BufferFlags, st.shm.is_some()));
            }
            let ch = st.channels as usize;
            let n = frames as usize * ch;
            let src = inp.pBuffer as *const f32;
            let dst = out.pBuffer as *mut f32;
            if src.is_null() || dst.is_null() {
                return;
            }
            let silent = inp.u32BufferFlags == BUFFER_SILENT;
            if silent {
                std::ptr::write_bytes(dst, 0, n);
            } else if src != dst as *const f32 {
                std::ptr::copy_nonoverlapping(src, dst, n);
            }
            out.u32BufferFlags = inp.u32BufferFlags;

            if st.shm.is_none() {
                // the app may not have been running yet; retry ~once a second
                st.retry += 1;
                if st.retry % 100 == 0 {
                    st.shm = open_shm();
                    sync_voices(&mut st);
                }
                return;
            }
            let base = st.shm.as_ref().unwrap().view;
            let hdr = &*(base as *const Header);
            hdr.heartbeat.fetch_add(1, Ordering::Relaxed);
            let master = f32::from_bits(hdr.master.load(Ordering::Relaxed));
            let step = SR as f64 / st.rate as f64;
            let out_s = std::slice::from_raw_parts_mut(dst, n);
            let mut wrote = false;

            // live voice changer on the mic itself (before the soundboard is mixed in)
            if hdr.voice_on.load(Ordering::Relaxed) != 0 {
                let vp = voice::VoiceParams {
                    pitch: f32::from_bits(hdr.voice_pitch.load(Ordering::Relaxed)).clamp(-12.0, 12.0),
                    robot: hdr.voice_robot.load(Ordering::Relaxed) != 0,
                    echo: f32::from_bits(hdr.voice_echo.load(Ordering::Relaxed)).clamp(0.0, 1.0),
                    loud: hdr.voice_loud.load(Ordering::Relaxed) != 0,
                    gain: f32::from_bits(hdr.voice_gain.load(Ordering::Relaxed)).clamp(0.0, 4.0),
                };
                let fx = &mut st.fx;
                for f in 0..frames as usize {
                    let frame = &mut out_s[f * ch..f * ch + ch];
                    let x = frame.iter().sum::<f32>() / ch as f32;
                    let y = fx.sample(x, &vp);
                    frame.iter_mut().for_each(|v| *v = y);
                }
                wrote = true;
            }
            for (i, v) in st.voices.iter_mut().enumerate() {
                let s = &hdr.slots[i];
                // stop first, then start: a play right after a stop must win
                let stop = s.stop.load(Ordering::Acquire);
                if stop != v.stop_seen {
                    v.stop_seen = stop;
                    v.active = false;
                }
                let seq = s.seq.load(Ordering::Acquire);
                if seq != v.seq_seen {
                    v.seq_seen = seq;
                    v.pos = 0.0;
                    v.len = (s.len.load(Ordering::Relaxed) as usize).min(SLOT_CAP);
                    v.gain = f32::from_bits(s.gain.load(Ordering::Relaxed));
                    v.active = v.len > 1;
                }
                if !v.active {
                    continue;
                }
                let data = std::slice::from_raw_parts(slot_data(base, i) as *const f32, v.len);
                let g = v.gain * master;
                for f in 0..frames as usize {
                    let k = v.pos as usize;
                    if k + 1 >= v.len {
                        v.active = false;
                        break;
                    }
                    let fr = (v.pos - k as f64) as f32;
                    let x = (data[k] + (data[k + 1] - data[k]) * fr) * g;
                    for c in 0..ch {
                        out_s[f * ch + c] += x;
                    }
                    v.pos += step;
                }
                wrote = true;
            }
            if wrote {
                for x in out_s.iter_mut() {
                    *x = x.clamp(-1.0, 1.0);
                }
                out.u32BufferFlags = BUFFER_VALID;
            }
        }
    }

    fn CalcInputFrames(&self, n: u32) -> u32 {
        n
    }

    fn CalcOutputFrames(&self, n: u32) -> u32 {
        n
    }
}

impl IAudioSystemEffects_Impl for MoneyBoardApo_Impl {}

unsafe fn passthrough(inp: &APO_CONNECTION_PROPERTY, out: &mut APO_CONNECTION_PROPERTY) {
    out.u32BufferFlags = inp.u32BufferFlags;
}

// ---------------------------------------------------------------- COM plumbing

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Option<&IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        log(&format!("CreateInstance (aggregated: {})", outer.is_some()));
        let inner: IAudioProcessingObject = MoneyBoardApo::new().into();
        let outer_raw = outer.map(|o| o.as_raw()).unwrap_or(std::ptr::null_mut());
        let hr = unsafe { agg::create(outer_raw, riid, ppv, inner) };
        if hr.is_err() {
            log(&format!("CreateInstance failed: {hr:?}"));
        }
        hr.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if rclsid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if FIRST.swap(false, Ordering::Relaxed) {
        log("hook DLL loaded by Windows audio");
    }
    if *rclsid != CLSID_MONEYBOARD_APO {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let f: IClassFactory = Factory.into();
    f.query(riid, ppv)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
