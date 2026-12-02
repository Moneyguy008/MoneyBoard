//! Hooks MoneyBoard into a real microphone (Clownfish-style) by registering
//! the MoneyBoard APO and attaching it as that mic's stream effect.
//! The original effect settings are backed up and restored on unhook.

use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;
use winreg::enums::*;
use winreg::{RegKey, RegValue};

pub const CLSID: &str = "{6D6F6E65-7942-6F61-7264-415030303031}";
const IID_APO: &str = "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}";
const CAPTURE: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";
const RENDER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
const OURS: &str = r"SOFTWARE\MoneyBoard";
const AUDIO_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio";

/// The hook DLL: built into the exe (single-file builds), else next to it.
#[cfg(embedded_apo)]
static EMBEDDED_DLL: &[u8] = include_bytes!(env!("MB_APO_DLL"));

fn hook_dll_bytes() -> Result<Vec<u8>> {
    #[cfg(embedded_apo)]
    {
        return Ok(EMBEDDED_DLL.to_vec());
    }
    #[allow(unreachable_code)]
    {
        let p = std::env::current_exe()?.parent().unwrap().join("moneyboard_apo.dll");
        std::fs::read(&p).map_err(|_| anyhow!("moneyboard_apo.dll is missing next to MoneyBoard.exe"))
    }
}

const FX_PREMIX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},1";
const FX_POSTMIX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},2";
const FX_SFX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5";
const FX_MFX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6";
const FX_EFX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7";
const FX_SFX_COMPOSITE: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},13";
const FX_MFX_COMPOSITE: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},14";
const FX_EFX_COMPOSITE: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},15";
const DISABLE_SYSFX: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";
// processing modes each effect slot declares support for
const MODES_SFX: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5";
const MODES_EFX: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},7";
const MODE_DEFAULT: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
const MODE_COMMUNICATIONS: &str = "{98951333-B9CD-48B1-A0A3-FF40682D73F7}";
const DEVICE_DESC: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";

// ---------------------------------------------------------------- read-only helpers (normal user)

#[derive(Clone)]
pub struct Mic {
    pub guid: String,
    pub name: String,
}

/// Active microphones as (registry guid, friendly name) + the default one's guid.
pub fn list_mics() -> (Vec<Mic>, Option<String>) {
    use windows::Win32::Media::Audio::{eCapture, eConsole, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
    use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
    const FRIENDLY: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    let mut mics = Vec::new();
    let mut default = None;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return (mics, None) };
        if let Ok(d) = en.GetDefaultAudioEndpoint(eCapture, eConsole) {
            if let Ok(id) = d.GetId() {
                default = id.to_string().ok().map(|s| guid_of(&s));
            }
        }
        if let Ok(coll) = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) {
            for i in 0..coll.GetCount().unwrap_or(0) {
                let Ok(dev) = coll.Item(i) else { continue };
                let Ok(id) = dev.GetId() else { continue };
                let Ok(id) = id.to_string() else { continue };
                let name = dev.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&FRIENDLY)).map(|v| v.to_string()).unwrap_or_default();
                mics.push(Mic { guid: guid_of(&id), name });
            }
        }
    }
    (mics, default)
}

fn guid_of(endpoint_id: &str) -> String {
    endpoint_id.rsplit("}.").next().unwrap_or(endpoint_id).to_string()
}

/// Which mic guid is currently hooked (if any).
pub fn hooked_mic() -> Option<String> {
    let k = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(OURS).ok()?;
    let g: String = k.get_value("HookedEndpoint").ok()?;
    if g.is_empty() {
        return None;
    }
    // double-check the effect is really still there
    let fx = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(format!(r"{CAPTURE}\{g}\FxProperties")).ok()?;
    let has = [FX_PREMIX, FX_POSTMIX, FX_SFX, FX_EFX].iter().any(|n| fx.get_value::<String, _>(n).map(|v| v.eq_ignore_ascii_case(CLSID)).unwrap_or(false));
    has.then_some(g)
}

// ---------------------------------------------------------------- elevated work

fn hklm() -> RegKey {
    RegKey::predef(HKEY_LOCAL_MACHINE)
}

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into())).join("MoneyBoard")
}

/// `mode`: None = pick automatically, or "efx" / "sfx" / "gfx" to force a slot.
pub fn install(guid: &str, mode: Option<&str>) -> Result<()> {
    // 0. only one mic hooked at a time
    let _ = unhook_all();

    // 1. write the hook DLL somewhere the audio service can read (not the user profile)
    let dir = install_dir();
    std::fs::create_dir_all(&dir)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let dest = dir.join(format!("MoneyBoardAPO-{stamp}.dll"));
    std::fs::write(&dest, hook_dll_bytes()?).context("write hook DLL")?;

    // Windows refuses unsigned audio plugins unless this is set (Clownfish,
    // Equalizer APO etc. set it too). Remember the old value for Unplug.
    if let Ok((audio, _)) = hklm().create_subkey(AUDIO_KEY) {
        let (ours, _) = hklm().create_subkey(OURS)?;
        if ours.get_raw_value("OrigDisableProtectedAudioDG").is_err() {
            match audio.get_value::<u32, _>("DisableProtectedAudioDG") {
                Ok(v) => ours.set_value("OrigDisableProtectedAudioDG", &v)?,
                Err(_) => ours.set_value("OrigDisableProtectedAudioDG", &"absent")?,
            }
        }
        audio.set_value("DisableProtectedAudioDG", &1u32)?;
    }
    // log folder the audio service (LOCAL SERVICE) can write to
    let logdir = PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into())).join("MoneyBoard");
    let _ = std::fs::create_dir_all(&logdir);
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("icacls").arg(&logdir).args(["/grant", "*S-1-1-0:(OI)(CI)M", "/q"]).creation_flags(0x0800_0000).status();
    }

    // 2. register the COM class + APO
    let (clsid, _) = hklm().create_subkey(format!(r"SOFTWARE\Classes\CLSID\{CLSID}"))?;
    clsid.set_value("", &"MoneyBoard mic hook")?;
    let (inproc, _) = clsid.create_subkey("InprocServer32")?;
    inproc.set_value("", &dest.to_string_lossy().to_string())?;
    inproc.set_value("ThreadingModel", &"Both")?;
    let (apo, _) = hklm().create_subkey(format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID}"))?;
    apo.set_value("FriendlyName", &"MoneyBoard")?;
    apo.set_value("Copyright", &"MoneyBoard")?;
    for (k, v) in [
        ("MajorVersion", 1u32),
        ("MinorVersion", 0),
        ("Flags", 0x0000_000F),
        ("MinInputConnections", 1),
        ("MaxInputConnections", 1),
        ("MinOutputConnections", 1),
        ("MaxOutputConnections", 1),
        ("MaxInstances", 0xFFFF_FFFF),
        ("NumAPOInterfaces", 1),
    ] {
        apo.set_value(k, &v)?;
    }
    apo.set_value("APOInterface0", &IID_APO)?;

    // 3. attach to the mic, backing up what was there
    let fx = hklm()
        .open_subkey_with_flags(format!(r"{CAPTURE}\{guid}\FxProperties"), KEY_READ | KEY_SET_VALUE)
        .context("open the mic's effect settings")?;
    let (backup, _) = hklm().create_subkey(format!(r"{OURS}\Backup\{guid}"))?;
    let touched = [FX_PREMIX, FX_POSTMIX, FX_SFX, FX_SFX_COMPOSITE, FX_EFX, FX_EFX_COMPOSITE, MODES_SFX, MODES_EFX, DISABLE_SYSFX];
    let mut absent: Vec<String> = Vec::new();
    for name in touched {
        match fx.get_raw_value(name) {
            Ok(v) => backup.set_raw_value(name, &v)?,
            Err(_) => absent.push(name.to_string()),
        }
    }
    backup.set_value("__absent", &absent)?;

    let has = |n: &str| fx.get_raw_value(n).is_ok();
    let has_new = [FX_SFX, FX_MFX, FX_EFX, FX_SFX_COMPOSITE, FX_MFX_COMPOSITE, FX_EFX_COMPOSITE].iter().any(|n| has(n));
    let has_legacy = has(FX_PREMIX) || has(FX_POSTMIX);
    let mode = match mode {
        Some(m) => m.to_string(),
        None if has_legacy && !has_new => "gfx".into(),
        None => "efx".into(),
    };
    let default_modes = vec![MODE_DEFAULT.to_string()];
    match mode.as_str() {
        // Legacy-mode mic (e.g. Clownfish installed): Windows runs the GFX
        // slot for everything recorded from the mic.
        "gfx" => {
            fx.set_value(FX_POSTMIX, &CLSID)?;
            let _ = fx.delete_value(FX_PREMIX);
        }
        // Per-app stream slot (fallback for drivers that ignore EFX).
        "sfx" => {
            fx.set_value(FX_SFX, &CLSID)?;
            if has(FX_SFX_COMPOSITE) {
                fx.set_value(FX_SFX_COMPOSITE, &vec![CLSID.to_string()])?;
            }
            if !has(MODES_SFX) {
                fx.set_value(MODES_SFX, &vec![MODE_DEFAULT.to_string(), MODE_COMMUNICATIONS.to_string()])?;
            }
        }
        // Newer-style mic: the endpoint slot runs on everything the mic records.
        _ => {
            fx.set_value(FX_EFX, &CLSID)?;
            if has(FX_EFX_COMPOSITE) {
                fx.set_value(FX_EFX_COMPOSITE, &vec![CLSID.to_string()])?;
            }
            if !has(MODES_EFX) {
                fx.set_value(MODES_EFX, &default_modes)?;
            }
        }
    }
    // make sure "audio enhancements" are on for this mic, or effects are skipped
    fx.set_value(DISABLE_SYSFX, &0u32)?;

    let (ours, _) = hklm().create_subkey(OURS)?;
    ours.set_value("HookedEndpoint", &guid)?;
    ours.set_value("HookMode", &mode)?;
    ours.set_value("HookVersion", &crate::proto::HOOK_VERSION)?;
    ours.set_value("DllPath", &dest.to_string_lossy().to_string())?;

    repair_cable_names();
    restart_audio();
    cleanup_old_dlls(&dest);
    Ok(())
}

/// Restore every hooked mic's original effects and unregister.
pub fn unhook_all() -> Result<()> {
    if let Ok(b) = hklm().open_subkey(format!(r"{OURS}\Backup")) {
        let guids: Vec<String> = b.enum_keys().filter_map(|k| k.ok()).collect();
        for g in guids {
            let Ok(bk) = b.open_subkey(&g) else { continue };
            if let Ok(fx) = hklm().open_subkey_with_flags(format!(r"{CAPTURE}\{g}\FxProperties"), KEY_READ | KEY_SET_VALUE) {
                let absent: Vec<String> = bk.get_value("__absent").unwrap_or_default();
                for name in &absent {
                    let _ = fx.delete_value(name);
                }
                for (name, v) in bk.enum_values().filter_map(|r| r.ok()) {
                    if name != "__absent" {
                        let _ = fx.set_raw_value(&name, &v);
                    }
                }
            }
            let _ = hklm().delete_subkey_all(format!(r"{OURS}\Backup\{g}"));
        }
    }
    if let Ok(o) = hklm().open_subkey_with_flags(OURS, KEY_SET_VALUE) {
        let _ = o.set_value("HookedEndpoint", &"");
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    unhook_all()?;
    // put the unsigned-plugin setting back the way we found it
    if let Ok(ours) = hklm().open_subkey_with_flags(OURS, KEY_READ | KEY_SET_VALUE) {
        if let Ok(v) = ours.get_raw_value("OrigDisableProtectedAudioDG") {
            if let Ok(audio) = hklm().open_subkey_with_flags(AUDIO_KEY, KEY_SET_VALUE) {
                if v.vtype == REG_DWORD {
                    let _ = audio.set_raw_value("DisableProtectedAudioDG", &v);
                } else {
                    let _ = audio.delete_value("DisableProtectedAudioDG");
                }
            }
            let _ = ours.delete_value("OrigDisableProtectedAudioDG");
        }
    }
    let _ = hklm().delete_subkey_all(format!(r"SOFTWARE\Classes\CLSID\{CLSID}"));
    let _ = hklm().delete_subkey_all(format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID}"));
    restart_audio();
    cleanup_old_dlls(&PathBuf::new());
    Ok(())
}

fn restart_audio() {
    use std::os::windows::process::CommandExt;
    let run = |args: &[&str]| {
        let _ = std::process::Command::new("net").args(args).creation_flags(0x0800_0000).status();
    };
    run(&["stop", "AudioEndpointBuilder", "/y"]);
    run(&["start", "Audiosrv"]);
}

fn cleanup_old_dlls(keep: &std::path::Path) {
    if let Ok(rd) = std::fs::read_dir(install_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p != keep && p.file_name().map(|n| n.to_string_lossy().starts_with("MoneyBoardAPO-")).unwrap_or(false) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// An earlier MoneyBoard version renamed the VB-Cable devices with a malformed
/// value; put their real names back.
fn repair_cable_names() {
    for (root, name) in [(CAPTURE, "CABLE Output"), (RENDER, "CABLE Input")] {
        let Ok(r) = hklm().open_subkey(root) else { continue };
        for g in r.enum_keys().filter_map(|k| k.ok()) {
            let Ok(p) = hklm().open_subkey_with_flags(format!(r"{root}\{g}\Properties"), KEY_READ | KEY_SET_VALUE) else { continue };
            if let Ok(v) = p.get_raw_value(DEVICE_DESC) {
                let v: RegValue = v;
                if v.vtype != REG_SZ {
                    let txt: String = v.bytes.chunks(2).map(|c| c[0] as char).filter(|c| c.is_ascii_graphic() || *c == ' ').collect();
                    if txt.contains("MoneyBoard") {
                        let _ = p.set_value(DEVICE_DESC, &name);
                    }
                }
            }
        }
    }
}

/// From the normal-user app: run MoneyBoard.exe elevated with `args` (one UAC prompt).
pub fn run_elevated(args: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let ps = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList '{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
        exe.display().to_string().replace('\'', "''"),
        args
    );
    use std::os::windows::process::CommandExt;
    let status = std::process::Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(0x0800_0000)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("cancelled, or it failed (exit {:?})", status.code()))
    }
}

/// Entry point for the elevated child process. Returns Some(exit code) if handled.
pub fn handle_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let log = |r: Result<()>| -> i32 {
        let msg = match &r {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("{e:#}"),
        };
        let _ = std::fs::write(std::env::temp_dir().join("moneyboard_install.log"), &msg);
        if r.is_ok() {
            0
        } else {
            1
        }
    };
    match args.get(1).map(|s| s.as_str()) {
        Some("--hook") => Some(log(args.get(2).ok_or_else(|| anyhow!("no mic")).and_then(|g| install(g, args.get(3).map(|s| s.as_str()))))),
        Some("--unhook") => Some(log(uninstall())),
        Some("--diagnostics") => {
            // MoneyBoard.exe --diagnostics  ->  writes moneyboard_diagnostics.txt next to the exe
            let (mics, def) = list_mics();
            let sel = def.and_then(|g| mics.into_iter().find(|m| m.guid == g));
            let out = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("moneyboard_diagnostics.txt")));
            if let Some(o) = out {
                let _ = std::fs::write(o, diagnostics(sel.as_ref(), false));
            }
            Some(0)
        }
        _ => None,
    }
}

/// Plain-text report of everything that decides whether the hook runs.
pub fn diagnostics(selected: Option<&Mic>, live: bool) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let lm = hklm();
    let _ = writeln!(s, "MoneyBoard {} diagnostics", env!("CARGO_PKG_VERSION"));
    if let Ok(k) = lm.open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") {
        let name: String = k.get_value("ProductName").unwrap_or_default();
        let ver: String = k.get_value("DisplayVersion").unwrap_or_default();
        let build: String = k.get_value("CurrentBuild").unwrap_or_default();
        let _ = writeln!(s, "Windows: {name} {ver} build {build}");
    }
    let (mics, def) = list_mics();
    let _ = writeln!(s, "Selected mic: {}", selected.map(|m| format!("{} {}", m.name, m.guid)).unwrap_or_else(|| "none".into()));
    let _ = writeln!(s, "Default mic: {}", def.as_deref().and_then(|g| mics.iter().find(|m| m.guid == g)).map(|m| format!("{} {}", m.name, m.guid)).unwrap_or_else(|| "none".into()));
    let hooked: String = lm.open_subkey(OURS).and_then(|k| k.get_value("HookedEndpoint")).unwrap_or_default();
    let _ = writeln!(s, "Hooked mic: {}", if hooked.is_empty() { "none".into() } else { hooked.clone() });
    let _ = writeln!(s, "Hook running (live): {live}  slot: {}", hook_mode().unwrap_or_else(|| "?".into()));
    let pad: Option<u32> = lm.open_subkey(AUDIO_KEY).and_then(|k| k.get_value("DisableProtectedAudioDG")).ok();
    let _ = writeln!(s, "DisableProtectedAudioDG: {pad:?}");
    let dll: String = lm.open_subkey(format!(r"SOFTWARE\Classes\CLSID\{CLSID}\InprocServer32")).and_then(|k| k.get_value("")).unwrap_or_default();
    let _ = writeln!(s, "Hook DLL: {dll} (exists: {})", !dll.is_empty() && std::path::Path::new(&dll).exists());
    let _ = writeln!(s, "APO registered: {}", lm.open_subkey(format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID}")).is_ok());
    for g in [Some(hooked.as_str()), selected.map(|m| m.guid.as_str())].into_iter().flatten().filter(|g| !g.is_empty()).collect::<std::collections::BTreeSet<_>>() {
        let _ = writeln!(s, "-- FxProperties {g}");
        match lm.open_subkey(format!(r"{CAPTURE}\{g}\FxProperties")) {
            Ok(fx) => {
                for (name, v) in fx.enum_values().filter_map(|r| r.ok()) {
                    let val = match v.vtype {
                        REG_SZ | REG_EXPAND_SZ => String::from_utf16_lossy(&v.bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect::<Vec<_>>()).trim_end_matches('\0').to_string(),
                        REG_MULTI_SZ => String::from_utf16_lossy(&v.bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect::<Vec<_>>()).trim_end_matches('\0').replace('\0', " | "),
                        REG_DWORD if v.bytes.len() >= 4 => u32::from_le_bytes([v.bytes[0], v.bytes[1], v.bytes[2], v.bytes[3]]).to_string(),
                        t => format!("<{t:?} {} bytes>", v.bytes.len()),
                    };
                    let _ = writeln!(s, "  {name} = {val}");
                }
            }
            Err(e) => {
                let _ = writeln!(s, "  (can't open: {e})");
            }
        }
    }
    let _ = writeln!(s, "-- last install result: {}", last_error());
    let log = PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into())).join(r"MoneyBoard\apo.log");
    match std::fs::read_to_string(&log) {
        Ok(t) => {
            let lines: Vec<&str> = t.lines().collect();
            let _ = writeln!(s, "-- hook log (last 25 of {} lines)", lines.len());
            for l in lines.iter().skip(lines.len().saturating_sub(25)) {
                let _ = writeln!(s, "  {l}");
            }
        }
        Err(_) => {
            let _ = writeln!(s, "-- hook log: none (Windows never loaded the hook)");
        }
    }
    s
}

/// Version of the hook DLL that's installed (1 = before versions were recorded).
pub fn installed_hook_version() -> u32 {
    hklm().open_subkey(OURS).and_then(|k| k.get_value::<u32, _>("HookVersion")).unwrap_or(1)
}

/// Which effect slot the hook is in ("gfx", "efx", "sfx"), if hooked.
pub fn hook_mode() -> Option<String> {
    hklm().open_subkey(OURS).and_then(|k| k.get_value::<String, _>("HookMode")).ok().filter(|m| !m.is_empty())
}

pub fn last_error() -> String {
    std::fs::read_to_string(std::env::temp_dir().join("moneyboard_install.log")).unwrap_or_default()
}
