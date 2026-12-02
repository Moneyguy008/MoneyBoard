//! Shared-memory protocol between MoneyBoard.exe and the mic hook (APO)
//! running inside Windows' audio engine (audiodg.exe).
//! The app copies a sound into a slot and bumps `seq`; every hooked mic
//! stream then plays it into the mic signal at its own sample rate.

use std::sync::atomic::{AtomicU32, AtomicU64};

pub const MAP_NAME: &str = "Global\\MoneyBoardAPO_v1";
pub const MAGIC: u32 = 0x4D42_5244; // "MBRD"
pub const SR: u32 = 48_000;
pub const SLOTS: usize = 6;
pub const SLOT_CAP: usize = SR as usize * 60; // 60 s per slot
pub const HEADER_SIZE: usize = 4096;
pub const TOTAL_SIZE: usize = HEADER_SIZE + SLOTS * SLOT_CAP * 4;

#[repr(C)]
pub struct SlotHdr {
    pub seq: AtomicU32,
    pub stop: AtomicU32,
    pub len: AtomicU32,
    pub gain: AtomicU32, // f32 bits
}

/// Bumped when the hook gains features; the app asks for a Reinstall if older.
pub const HOOK_VERSION: u32 = 2;

#[repr(C)]
pub struct Header {
    pub magic: AtomicU32,
    pub master: AtomicU32, // f32 bits
    pub heartbeat: AtomicU64,
    pub slots: [SlotHdr; SLOTS],
    // ---- v2 (appended so v1 hooks still read the fields above correctly)
    /// highest HOOK_VERSION of any hook attached (0 = v1 hook)
    pub hook_version: AtomicU32,
    pub voice_on: AtomicU32,
    pub voice_pitch: AtomicU32, // f32 bits, semitones
    pub voice_robot: AtomicU32,
    pub voice_echo: AtomicU32, // f32 bits, 0..1
    pub voice_loud: AtomicU32,
    pub voice_gain: AtomicU32, // f32 bits
}

/// # Safety
/// `base` must point at a mapped view of at least TOTAL_SIZE bytes.
pub unsafe fn slot_data(base: *mut u8, slot: usize) -> *mut f32 {
    base.add(HEADER_SIZE + slot * SLOT_CAP * 4) as *mut f32
}
