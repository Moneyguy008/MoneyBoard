//! Loads the built DLL like audiodg would and pushes fake audio through it.
use std::ffi::c_void;
use windows::core::{Interface, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

fn main() {
    unsafe {
        let path: Vec<u16> = std::env::args().nth(1).expect("dll path").encode_utf16().chain(Some(0)).collect();
        let lib = LoadLibraryW(PCWSTR(path.as_ptr())).expect("load dll");
        let f: GetClassObject = std::mem::transmute(GetProcAddress(lib, PCSTR(b"DllGetClassObject\0".as_ptr())).expect("export"));
        let clsid = GUID::from_u128(0x6d6f6e65_7942_6f61_7264_415030303031);
        let mut p = std::ptr::null_mut();
        f(&clsid, &IClassFactory::IID, &mut p).ok().expect("class factory");
        let cf = IClassFactory::from_raw(p);
        let apo: IAudioProcessingObject = cf.CreateInstance(None).expect("create");
        let rt: IAudioProcessingObjectRT = apo.cast().expect("RT iface");
        let _cfg: IAudioProcessingObjectConfiguration = apo.cast().expect("config iface");
        let _fx: IAudioSystemEffects = apo.cast().expect("system effects iface");
        let props = apo.GetRegistrationProperties().expect("reg props");
        let props = &*props;
        let name = String::from_utf16_lossy(&props.szFriendlyName[..10]);
        println!("APO created: {name}, clsid ok: {}", props.clsid == clsid);
        apo.Initialize(&[]).expect("init");

        // fake 10ms mono buffer, valid + silent cases, in-place
        let mut buf = vec![0.25f32; 480];
        let mut prop = APO_CONNECTION_PROPERTY { pBuffer: buf.as_mut_ptr() as usize, u32ValidFrameCount: 480, u32BufferFlags: BUFFER_VALID, u32Signature: 0 };
        let mut pin: *const APO_CONNECTION_PROPERTY = &prop;
        let mut pout: *mut APO_CONNECTION_PROPERTY = &mut prop;
        for _ in 0..300 {
            rt.APOProcess(1, &mut pin, 1, &mut pout);
        }
        println!("processed 300 buffers; sample = {} (expect 0.25 passthrough)", buf[100]);
        prop.u32BufferFlags = BUFFER_SILENT;
        pin = &prop;
        rt.APOProcess(1, &mut pin, 1, &mut pout);
        println!("silent buffer -> {} (expect 0)", buf[100]);
        println!("frames calc: {}", rt.CalcOutputFrames(480));

        // ---- aggregated creation, like audiodg does it (any IUnknown works as the outer)
        let outer: windows::core::IUnknown = cf.cast().unwrap();
        let vt = cf.vtable();
        let mut nd = std::ptr::null_mut();
        (vt.CreateInstance)(cf.as_raw(), outer.as_raw(), &windows::core::IUnknown::IID, &mut nd).ok().expect("aggregated create");
        let nd_vt = &**(nd as *const *const windows::core::IUnknown_Vtbl);
        let mut p2 = std::ptr::null_mut();
        (nd_vt.QueryInterface)(nd, &IAudioProcessingObject::IID, &mut p2).ok().expect("QI APO via inner");
        {
            let apo2 = IAudioProcessingObject::from_raw(p2);
            let mut p3 = std::ptr::null_mut();
            (nd_vt.QueryInterface)(nd, &IAudioProcessingObjectRT::IID, &mut p3).ok().expect("QI RT via inner");
            let rt2 = IAudioProcessingObjectRT::from_raw(p3);
            apo2.Initialize(&[]).expect("init (aggregated)");
            let props2 = &*apo2.GetRegistrationProperties().expect("props (aggregated)");
            let mut buf2 = vec![0.5f32; 480];
            let mut pr = APO_CONNECTION_PROPERTY { pBuffer: buf2.as_mut_ptr() as usize, u32ValidFrameCount: 480, u32BufferFlags: BUFFER_VALID, u32Signature: 0 };
            let mut i: *const APO_CONNECTION_PROPERTY = &pr;
            let mut o: *mut APO_CONNECTION_PROPERTY = &mut pr;
            for _ in 0..100 {
                rt2.APOProcess(1, &mut i, 1, &mut o);
            }
            println!("aggregated: clsid ok {}, sample {} (expect 0.5)", props2.clsid == clsid, buf2[7]);
        }
        let left = (nd_vt.Release)(nd);
        println!("inner released, refs left = {left} (expect 0)");
        println!("SMOKE OK");
    }
}
