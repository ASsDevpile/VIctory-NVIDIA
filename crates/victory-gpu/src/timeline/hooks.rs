//! The wrappers around what threads wait and wake each other with. The
//! title's imports are bound to them ([`import`]), and the entries of our
//! own import table point at them, if a timeline was asked for; else nothing
//! is wrapped. While nothing is recorded a wrapper is a load and a jump.

use std::ffi::{CStr, c_void};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

use super::record::{capture_id, kernel, standing, stood_at, ticks, waited, woken};

type Handle = *mut c_void;

macro_rules! wrapped {
    ($($index:literal $name:ident ($($arg:ident: $type:ty),*) $(-> $result:ty)? => $body:expr;)*) => {
        /// The functions wrapped, by name: their own addresses, ours.
        static TABLE: [(&str, AtomicUsize, usize); [$($index),*].len()] = [
            $((stringify!($name), AtomicUsize::new(0), $index)),*
        ];

        fn wrapper(index: usize) -> usize {
            match index {
                $($index => wrappers::$name as *const () as usize,)*
                _ => 0,
            }
        }

        #[allow(non_snake_case)]
        mod wrappers {
            use super::*;
            $(
                pub(super) unsafe extern "system" fn $name($($arg: $type),*) $(-> $result)? {
                    // SAFETY: the function of that name, as the system has it
                    // (or the module the title imports it from).
                    let real: unsafe extern "system" fn($($type),*) $(-> $result)? =
                        unsafe { std::mem::transmute(TABLE[$index].1.load(Ordering::Relaxed)) };
                    let capture = capture_id();
                    if capture == 0 {
                        // SAFETY: the caller's own call.
                        return unsafe { real($($arg),*) };
                    }
                    ($body)(capture, real)
                }
            )*
        }
    };
}

/// Runs `call`, a wait on `object` that may be long; what the caller may
/// ask [`GetLastError`] about stays.
///
/// [`GetLastError`]: windows_sys::Win32::Foundation::GetLastError
fn wait<T>(capture: u64, name: &'static str, object: u64, call: impl FnOnce() -> T) -> T {
    // SAFETY: save this thread's last error across recorder work.
    let incoming = unsafe { GetLastError() };
    let t0 = ticks();
    let registration = standing(capture, object);
    // SAFETY: restore the incoming value for the real API.
    unsafe { SetLastError(incoming) };
    let result = call();
    // SAFETY: plain queries of this thread's own.
    unsafe {
        let error = GetLastError();
        let t1 = ticks();
        drop(registration);
        waited(capture, name, object, t0, t1);
        SetLastError(error);
    }
    result
}

/// Runs `call`, a call of the kernel's on `bytes`.
fn measured<T>(capture: u64, name: &'static str, bytes: usize, call: impl FnOnce() -> T) -> T {
    // SAFETY: save this thread's last error across recorder work.
    let incoming = unsafe { GetLastError() };
    let t0 = ticks();
    // SAFETY: restore the incoming value for the real API.
    unsafe { SetLastError(incoming) };
    let result = call();
    // SAFETY: plain queries of this thread's own.
    unsafe {
        let error = GetLastError();
        kernel(capture, name, bytes as u64, t0);
        SetLastError(error);
    }
    result
}

/// The function `name` of the table, as the system has it.
fn real(name: &str) -> usize {
    TABLE.iter().find(|t| t.0 == name).map_or(0, |t| t.1.load(Ordering::Relaxed))
}

/// `take(lock)`, a try that does not wait, then `wait`.
fn lock_of(capture: u64, name: &'static str, lock: Handle, take: &str, call: impl FnOnce()) {
    let critical = take == "TryEnterCriticalSection";
    let take = real(take);
    if take != 0 {
        // SAFETY: the table holds the named API. The critical-section try
        // returns BOOL; the two SRW tries return BOOLEAN.
        let taken = unsafe {
            let incoming = GetLastError();
            let taken = if critical {
                std::mem::transmute::<usize, unsafe extern "system" fn(Handle) -> i32>(take)(lock) != 0
            } else {
                std::mem::transmute::<usize, unsafe extern "system" fn(Handle) -> u8>(take)(lock) != 0
            };
            SetLastError(incoming);
            taken
        };
        if taken {
            return;
        }
    }
    wait(capture, name, lock as u64, call);
}

fn wake(capture: u64, filtered: bool, name: &'static str, object: Handle) {
    let object = object as u64;
    if filtered && !stood_at(object) {
        return;
    }
    // SAFETY: leave the real wake its caller's incoming last error.
    unsafe {
        let incoming = GetLastError();
        woken(capture, name, object);
        SetLastError(incoming);
    }
}

wrapped! {
    0 WaitForSingleObject(object: Handle, ms: u32) -> u32 => |capture, real: unsafe extern "system" fn(Handle, u32) -> u32| {
        // SAFETY: the caller's own call (so below).
        wait(capture, "WaitForSingleObject", object as u64, || unsafe { real(object, ms) })
    };
    1 WaitForSingleObjectEx(object: Handle, ms: u32, alertable: i32) -> u32 => |capture, real: unsafe extern "system" fn(Handle, u32, i32) -> u32| {
        wait(capture, "WaitForSingleObjectEx", object as u64, || unsafe { real(object, ms, alertable) })
    };
    2 Sleep(ms: u32) => |capture, real: unsafe extern "system" fn(u32)| {
        wait(capture, "Sleep", 0, || unsafe { real(ms) })
    };
    3 SleepEx(ms: u32, alertable: i32) -> u32 => |capture, real: unsafe extern "system" fn(u32, i32) -> u32| {
        wait(capture, "SleepEx", 0, || unsafe { real(ms, alertable) })
    };
    4 SetEvent(object: Handle) -> i32 => |capture, real: unsafe extern "system" fn(Handle) -> i32| {
        wake(capture, false, "SetEvent", object);
        unsafe { real(object) }
    };
    5 ReleaseSemaphore(object: Handle, count: i32, before: *mut i32) -> i32 => |capture, real: unsafe extern "system" fn(Handle, i32, *mut i32) -> i32| {
        wake(capture, false, "ReleaseSemaphore", object);
        unsafe { real(object, count, before) }
    };
    6 ReleaseMutex(object: Handle) -> i32 => |capture, real: unsafe extern "system" fn(Handle) -> i32| {
        wake(capture, false, "ReleaseMutex", object);
        unsafe { real(object) }
    };
    7 EnterCriticalSection(lock: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        lock_of(capture, "EnterCriticalSection", lock, "TryEnterCriticalSection", || unsafe { real(lock) })
    };
    8 LeaveCriticalSection(lock: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "LeaveCriticalSection", lock);
        unsafe { real(lock) }
    };
    9 AcquireSRWLockExclusive(lock: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        lock_of(capture, "AcquireSRWLockExclusive", lock, "TryAcquireSRWLockExclusive", || unsafe { real(lock) })
    };
    10 ReleaseSRWLockExclusive(lock: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "ReleaseSRWLockExclusive", lock);
        unsafe { real(lock) }
    };
    11 AcquireSRWLockShared(lock: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        lock_of(capture, "AcquireSRWLockShared", lock, "TryAcquireSRWLockShared", || unsafe { real(lock) })
    };
    12 ReleaseSRWLockShared(lock: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "ReleaseSRWLockShared", lock);
        unsafe { real(lock) }
    };
    13 WaitOnAddress(at: Handle, compare: Handle, size: usize, ms: u32) -> i32 => |capture, real: unsafe extern "system" fn(Handle, Handle, usize, u32) -> i32| {
        wait(capture, "WaitOnAddress", at as u64, || unsafe { real(at, compare, size, ms) })
    };
    14 WakeByAddressSingle(at: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "WakeByAddressSingle", at);
        unsafe { real(at) }
    };
    15 WakeByAddressAll(at: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "WakeByAddressAll", at);
        unsafe { real(at) }
    };
    16 SleepConditionVariableSRW(at: Handle, lock: Handle, ms: u32, flags: u32) -> i32 => |capture, real: unsafe extern "system" fn(Handle, Handle, u32, u32) -> i32| {
        wait(capture, "SleepConditionVariableSRW", at as u64, || unsafe { real(at, lock, ms, flags) })
    };
    17 SleepConditionVariableCS(at: Handle, lock: Handle, ms: u32) -> i32 => |capture, real: unsafe extern "system" fn(Handle, Handle, u32) -> i32| {
        wait(capture, "SleepConditionVariableCS", at as u64, || unsafe { real(at, lock, ms) })
    };
    18 WakeConditionVariable(at: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "WakeConditionVariable", at);
        unsafe { real(at) }
    };
    19 WakeAllConditionVariable(at: Handle) => |capture, real: unsafe extern "system" fn(Handle)| {
        wake(capture, true, "WakeAllConditionVariable", at);
        unsafe { real(at) }
    };
    20 WaitForMultipleObjects(count: u32, objects: *const Handle, all: i32, ms: u32) -> u32 => |capture, real: unsafe extern "system" fn(u32, *const Handle, i32, u32) -> u32| {
        // (Named by the first of them.)
        // SAFETY: the caller passes `count` handles.
        let first = if count > 0 && !objects.is_null() { (unsafe { *objects }) as u64 } else { 0 };
        wait(capture, "WaitForMultipleObjects", first, || unsafe { real(count, objects, all, ms) })
    };
    21 GetWriteWatch(flags: u32, at: Handle, size: usize, found: Handle, count: Handle, granularity: Handle) -> u32 => |capture, real: unsafe extern "system" fn(u32, Handle, usize, Handle, Handle, Handle) -> u32| {
        measured(capture, "GetWriteWatch", size, || unsafe { real(flags, at, size, found, count, granularity) })
    };
    22 VirtualProtect(at: Handle, size: usize, new: u32, old: Handle) -> i32 => |capture, real: unsafe extern "system" fn(Handle, usize, u32, Handle) -> i32| {
        measured(capture, "VirtualProtect", size, || unsafe { real(at, size, new, old) })
    };
    23 ReadProcessMemory(process: Handle, at: Handle, to: Handle, size: usize, done: Handle) -> i32 => |capture, real: unsafe extern "system" fn(Handle, Handle, Handle, usize, Handle) -> i32| {
        measured(capture, "ReadProcessMemory", size, || unsafe { real(process, at, to, size, done) })
    };
    24 VirtualQuery(at: Handle, info: Handle, size: usize) -> usize => |capture, real: unsafe extern "system" fn(Handle, Handle, usize) -> usize| {
        measured(capture, "VirtualQuery", 0, || unsafe { real(at, info, size) })
    };
    25 VirtualAlloc(at: Handle, size: usize, kind: u32, protect: u32) -> Handle => |capture, real: unsafe extern "system" fn(Handle, usize, u32, u32) -> Handle| {
        measured(capture, "VirtualAlloc", size, || unsafe { real(at, size, kind, protect) })
    };
    26 VirtualFree(at: Handle, size: usize, kind: u32) -> i32 => |capture, real: unsafe extern "system" fn(Handle, usize, u32) -> i32| {
        measured(capture, "VirtualFree", size, || unsafe { real(at, size, kind) })
    };
    27 _Mtx_lock(lock: Handle) -> i32 => |capture, real: unsafe extern "system" fn(Handle) -> i32| {
        wait(capture, "_Mtx_lock", lock as u64, || unsafe { real(lock) })
    };
    28 _Mtx_unlock(lock: Handle) -> i32 => |capture, real: unsafe extern "system" fn(Handle) -> i32| {
        wake(capture, true, "_Mtx_unlock", lock);
        unsafe { real(lock) }
    };
    29 TryEnterCriticalSection(lock: Handle) -> i32 => |_, real: unsafe extern "system" fn(Handle) -> i32| unsafe { real(lock) };
    30 TryAcquireSRWLockExclusive(lock: Handle) -> u8 => |_, real: unsafe extern "system" fn(Handle) -> u8| unsafe { real(lock) };
    31 TryAcquireSRWLockShared(lock: Handle) -> u8 => |_, real: unsafe extern "system" fn(Handle) -> u8| unsafe { real(lock) };
}

/// The wrappers from here on are there for their real functions only.
const ONLY_REAL: usize = 29;

/// Asks the system for the real functions, and points our own import table
/// at the wrappers: once, if a timeline is wanted.
fn arm() -> bool {
    static ONCE: Once = Once::new();
    if !super::record::wanted() {
        return false;
    }
    ONCE.call_once(wrap_own);
    true
}

/// See [`arm`].
pub(super) fn wrap_own() {
    find_real();
    // SAFETY: our own module's mapped image.
    let changed = unsafe { wrap_imports() };
    tracing::info!(changed, "the timeline's wrappers are in (VICTORY_TIMELINE)");
}

fn find_real() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    for dll in [c"kernelbase.dll", c"kernel32.dll", c"ntdll.dll"] {
        // SAFETY: NUL-terminated names of modules every process has.
        let module = unsafe { GetModuleHandleA(dll.as_ptr().cast()) };
        for (name, at, _) in &TABLE {
            if at.load(Ordering::Relaxed) == 0 && !module.is_null() {
                let text = std::ffi::CString::new(*name).expect("a plain name");
                // SAFETY: as above.
                if let Some(f) = unsafe { GetProcAddress(module, text.as_ptr().cast()) } {
                    at.store(f as *const () as usize, Ordering::Relaxed);
                }
            }
        }
    }
}

/// What the title's import `name`, found at `address`, is bound to: the
/// address itself, or our wrapper of it.
pub fn import(name: &str, address: usize) -> usize {
    if !arm() {
        return address;
    }
    let Some((i, (_, at, _))) = TABLE.iter().enumerate().find(|(i, t)| *i < ONLY_REAL && t.0 == name) else {
        return address;
    };
    if at.load(Ordering::Relaxed) == 0 {
        at.store(address, Ordering::Relaxed);
    }
    wrapper(i)
}

/// Points the entries of our own import table that are in [`TABLE`] at the
/// wrappers: how many.
///
/// # Safety
/// The process's module is mapped as the loader left it.
unsafe fn wrap_imports() -> usize {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    // SAFETY: a plain query.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let mut changed = 0;
    // SAFETY: the headers, the import directory and the tables it names lie
    // in the mapped image, as the loader read them; an entry is eight bytes,
    // aligned, and made writable for the store.
    unsafe {
        let at = |rva: u32| base + rva as usize;
        let read = |at: usize| (at as *const u32).read_unaligned();
        let headers = at(read(base + 0x3c));
        // The second data directory of the 64-bit optional header: imports.
        let mut descriptor = at(read(headers + 0x18 + 0x70 + 8));
        loop {
            let (names, first) = (read(descriptor), read(descriptor + 16));
            if first == 0 {
                break;
            }
            let names = if names != 0 { names } else { first };
            for i in 0.. {
                let entry = (at(names) as *const u64).add(i).read_unaligned();
                if entry == 0 {
                    break;
                }
                if entry >> 63 != 0 {
                    continue; // by number
                }
                let name = CStr::from_ptr((at(entry as u32) + 2) as *const _);
                let Some(index) = TABLE[..ONLY_REAL].iter().position(|t| t.0.as_bytes() == name.to_bytes()) else {
                    continue;
                };
                if TABLE[index].1.load(Ordering::Relaxed) == 0 {
                    continue;
                }
                let slot = (at(first) as *mut usize).add(i);
                let (mut old, mut ignored) = (0, 0);
                if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) != 0 {
                    (*slot.cast::<AtomicUsize>()).store(wrapper(index), Ordering::SeqCst);
                    VirtualProtect(slot.cast(), 8, old, &mut ignored);
                    changed += 1;
                }
            }
            descriptor += 20;
        }
    }
    changed
}
