//! COM aggregation wrapper. Windows' audio engine creates APOs *aggregated*
//! (it passes an outer IUnknown to CreateInstance). windows-rs objects can't
//! be aggregated, so this hand-written object exposes the APO interfaces with
//! IUnknown calls delegated to the outer object, and forwards the real work
//! to the inner windows-rs implementation.

use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Media::Audio::Apo::*;

#[repr(C)]
pub struct Agg {
    nd: *const IUnknown_Vtbl,
    apo_v: *const IAudioProcessingObject_Vtbl,
    rt_v: *const IAudioProcessingObjectRT_Vtbl,
    cfg_v: *const IAudioProcessingObjectConfiguration_Vtbl,
    fx_v: *const IAudioSystemEffects_Vtbl,
    refs: AtomicU32,
    outer: *mut c_void,
    apo: IAudioProcessingObject,
    rt: IAudioProcessingObjectRT,
    cfg: IAudioProcessingObjectConfiguration,
}

#[inline]
unsafe fn agg(this: *mut c_void, off: usize) -> &'static Agg {
    &*((this as *mut u8).sub(off) as *const Agg)
}

unsafe fn unk_vt(p: *mut c_void) -> &'static IUnknown_Vtbl {
    &**(p as *const *const IUnknown_Vtbl)
}

// ---------------------------------------------------------------- non-delegating IUnknown

unsafe extern "system" fn nd_qi(this: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let a = this as *mut Agg;
    let iid = *riid;
    let p: *mut c_void = if iid == IUnknown::IID {
        std::ptr::addr_of_mut!((*a).nd) as *mut c_void
    } else if iid == IAudioProcessingObject::IID {
        std::ptr::addr_of_mut!((*a).apo_v) as *mut c_void
    } else if iid == IAudioProcessingObjectRT::IID {
        std::ptr::addr_of_mut!((*a).rt_v) as *mut c_void
    } else if iid == IAudioProcessingObjectConfiguration::IID {
        std::ptr::addr_of_mut!((*a).cfg_v) as *mut c_void
    } else if iid == IAudioSystemEffects::IID {
        std::ptr::addr_of_mut!((*a).fx_v) as *mut c_void
    } else {
        *ppv = std::ptr::null_mut();
        return E_NOINTERFACE;
    };
    (unk_vt(p).AddRef)(p);
    *ppv = p;
    S_OK
}

unsafe extern "system" fn nd_addref(this: *mut c_void) -> u32 {
    (*(this as *mut Agg)).refs.fetch_add(1, Ordering::AcqRel) + 1
}

unsafe extern "system" fn nd_release(this: *mut c_void) -> u32 {
    let a = this as *mut Agg;
    let r = (*a).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if r == 0 {
        drop(Box::from_raw(a));
    }
    r
}

static ND_VTBL: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: nd_qi, AddRef: nd_addref, Release: nd_release };

// ---------------------------------------------------------------- delegating IUnknown (per interface)

macro_rules! delegating {
    ($qi:ident, $ar:ident, $rl:ident, $field:ident) => {
        unsafe extern "system" fn $qi(this: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
            let o = agg(this, offset_of!(Agg, $field)).outer;
            (unk_vt(o).QueryInterface)(o, riid, ppv)
        }
        unsafe extern "system" fn $ar(this: *mut c_void) -> u32 {
            let o = agg(this, offset_of!(Agg, $field)).outer;
            (unk_vt(o).AddRef)(o)
        }
        unsafe extern "system" fn $rl(this: *mut c_void) -> u32 {
            let o = agg(this, offset_of!(Agg, $field)).outer;
            (unk_vt(o).Release)(o)
        }
    };
}
delegating!(apo_qi, apo_ar, apo_rl, apo_v);
delegating!(rt_qi, rt_ar, rt_rl, rt_v);
delegating!(cfg_qi, cfg_ar, cfg_rl, cfg_v);
delegating!(fx_qi, fx_ar, fx_rl, fx_v);

// ---------------------------------------------------------------- forwarders

macro_rules! inner {
    ($this:expr, $field:ident, $iface:ident) => {{
        let a = agg($this, offset_of!(Agg, $field));
        (a.$iface.vtable(), a.$iface.as_raw())
    }};
}

unsafe extern "system" fn apo_reset(t: *mut c_void) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.Reset)(p)
}
unsafe extern "system" fn apo_latency(t: *mut c_void, x: *mut i64) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.GetLatency)(p, x)
}
unsafe extern "system" fn apo_regprops(t: *mut c_void, x: *mut *mut APO_REG_PROPERTIES) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.GetRegistrationProperties)(p, x)
}
unsafe extern "system" fn apo_init(t: *mut c_void, n: u32, d: *const u8) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.Initialize)(p, n, d)
}
unsafe extern "system" fn apo_infmt(t: *mut c_void, a: *mut c_void, b: *mut c_void, c: *mut *mut c_void) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.IsInputFormatSupported)(p, a, b, c)
}
unsafe extern "system" fn apo_outfmt(t: *mut c_void, a: *mut c_void, b: *mut c_void, c: *mut *mut c_void) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.IsOutputFormatSupported)(p, a, b, c)
}
unsafe extern "system" fn apo_chans(t: *mut c_void, x: *mut u32) -> HRESULT {
    let (v, p) = inner!(t, apo_v, apo);
    (v.GetInputChannelCount)(p, x)
}

unsafe extern "system" fn rt_process(t: *mut c_void, ni: u32, pi: *const *const APO_CONNECTION_PROPERTY, no: u32, po: *mut *mut APO_CONNECTION_PROPERTY) {
    let (v, p) = inner!(t, rt_v, rt);
    (v.APOProcess)(p, ni, pi, no, po)
}
unsafe extern "system" fn rt_in(t: *mut c_void, n: u32) -> u32 {
    let (v, p) = inner!(t, rt_v, rt);
    (v.CalcInputFrames)(p, n)
}
unsafe extern "system" fn rt_out(t: *mut c_void, n: u32) -> u32 {
    let (v, p) = inner!(t, rt_v, rt);
    (v.CalcOutputFrames)(p, n)
}

unsafe extern "system" fn cfg_lock(t: *mut c_void, ni: u32, pi: *const *const APO_CONNECTION_DESCRIPTOR, no: u32, po: *const *const APO_CONNECTION_DESCRIPTOR) -> HRESULT {
    let (v, p) = inner!(t, cfg_v, cfg);
    (v.LockForProcess)(p, ni, pi, no, po)
}
unsafe extern "system" fn cfg_unlock(t: *mut c_void) -> HRESULT {
    let (v, p) = inner!(t, cfg_v, cfg);
    (v.UnlockForProcess)(p)
}

static APO_VTBL: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: apo_qi, AddRef: apo_ar, Release: apo_rl },
    Reset: apo_reset,
    GetLatency: apo_latency,
    GetRegistrationProperties: apo_regprops,
    Initialize: apo_init,
    IsInputFormatSupported: apo_infmt,
    IsOutputFormatSupported: apo_outfmt,
    GetInputChannelCount: apo_chans,
};
static RT_VTBL: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: rt_qi, AddRef: rt_ar, Release: rt_rl },
    APOProcess: rt_process,
    CalcInputFrames: rt_in,
    CalcOutputFrames: rt_out,
};
static CFG_VTBL: IAudioProcessingObjectConfiguration_Vtbl = IAudioProcessingObjectConfiguration_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: cfg_qi, AddRef: cfg_ar, Release: cfg_rl },
    LockForProcess: cfg_lock,
    UnlockForProcess: cfg_unlock,
};
static FX_VTBL: IAudioSystemEffects_Vtbl = IAudioSystemEffects_Vtbl { base__: IUnknown_Vtbl { QueryInterface: fx_qi, AddRef: fx_ar, Release: fx_rl } };

/// IClassFactory::CreateInstance body; supports both aggregated and normal creation.
pub unsafe fn create(outer: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void, inner: IAudioProcessingObject) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if !outer.is_null() && *riid != IUnknown::IID {
        return CLASS_E_NOAGGREGATION; // COM rule: aggregation must ask for IUnknown
    }
    let (rt, cfg) = match (inner.cast::<IAudioProcessingObjectRT>(), inner.cast::<IAudioProcessingObjectConfiguration>()) {
        (Ok(r), Ok(c)) => (r, c),
        _ => return E_NOINTERFACE,
    };
    let a = Box::into_raw(Box::new(Agg {
        nd: &ND_VTBL,
        apo_v: &APO_VTBL,
        rt_v: &RT_VTBL,
        cfg_v: &CFG_VTBL,
        fx_v: &FX_VTBL,
        refs: AtomicU32::new(1),
        outer: std::ptr::null_mut(),
        apo: inner,
        rt,
        cfg,
    }));
    if outer.is_null() {
        (*a).outer = a as *mut c_void; // not aggregated: delegate to ourselves
        let hr = nd_qi(a as *mut c_void, riid, ppv);
        nd_release(a as *mut c_void);
        hr
    } else {
        (*a).outer = outer; // weak, per COM aggregation rules
        *ppv = a as *mut c_void; // our non-delegating IUnknown, ref owned by the outer
        S_OK
    }
}
