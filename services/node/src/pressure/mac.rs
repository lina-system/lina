use super::{Policy, Presence, Signal, any_running, mac_signal};
use std::ffi::c_void;
use std::process::{Command, ExitCode};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the last audio reading failed, so that a Mac that stays closed says why once, not on every poll.
static UNREADABLE: AtomicBool = AtomicBool::new(false);

fn output(program: &str, args: &[&str]) -> Option<String> {
    let result = Command::new(program).args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).ok())
        .flatten()
}

pub(super) fn beside_server() -> bool {
    std::env::var_os("HOME").is_some_and(|h| std::path::Path::new(&h).join("lina-server").is_dir())
}

pub(super) fn sample(policy: &mut Policy) -> Option<Signal> {
    let level = output(
        "/usr/sbin/sysctl",
        &["-n", "kern.memorystatus_vm_pressure_level"],
    )?
    .trim()
    .parse()
    .ok()?;
    let presence = beside_server().then(|| {
        policy.role_mib = policy.role_mib.saturating_add(2048);
        let recording = recording();
        if !UNREADABLE.swap(recording.is_none(), Ordering::Relaxed) && recording.is_none() {
            eprintln!("lina-node: cannot read the audio input state; no new work until it can");
        }
        Presence {
            idle_seconds: idle_seconds(),
            recording,
        }
    });
    mac_signal(level, presence)
}

fn idle_seconds() -> Option<u64> {
    let text = output("/usr/sbin/ioreg", &["-c", "IOHIDSystem", "-r", "-d", "1"])?;
    let nanos = text
        .lines()
        .find_map(|l| l.split_once("\"HIDIdleTime\" = "))?
        .1
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(nanos / 1_000_000_000)
}

/// CoreAudio refreshes a process's view of its devices on the main run loop, which the node never
/// runs: a later reading in this process could repeat the first one forever. A new process per
/// reading starts from the current state.
fn recording() -> Option<bool> {
    let node = std::env::current_exe().ok()?;
    match output(node.to_str()?, &["audio-input"])?.trim() {
        "running" => Some(true),
        "idle" => Some(false),
        _ => None,
    }
}

/// `lina-node audio-input`: prints whether any audio input runs in any process. It reads device
/// state only, opens no stream, and so needs no microphone permission.
pub fn audio_input() -> ExitCode {
    // SAFETY: `alarm` takes no pointers. SIGALRM keeps its default action, so an audio service
    // that never answers ends this process instead of holding up the node's lease renewals.
    unsafe { libc::alarm(2) };
    let running = devices().and_then(|ids| {
        let readings: Vec<_> = ids.into_iter().map(input_running).collect();
        any_running(&readings)
    });
    match running {
        Some(running) => {
            println!("{}", if running { "running" } else { "idle" });
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("lina-node: cannot read the audio input state");
            ExitCode::FAILURE
        }
    }
}

const SYSTEM: u32 = 1; // kAudioObjectSystemObject
const DEVICES: Address = Address::new(b"dev#", b"glob"); // kAudioHardwarePropertyDevices
const INPUT_STREAMS: Address = Address::new(b"stm#", b"inpt"); // kAudioDevicePropertyStreams
const RUNNING: Address = Address::new(b"gone", b"glob"); // ...DeviceIsRunningSomewhere

fn devices() -> Option<Vec<u32>> {
    let size = data_size(SYSTEM, &DEVICES)?;
    let mut ids = vec![0; usize::try_from(size).ok()? / size_of::<u32>()];
    let read = data(SYSTEM, &DEVICES, &mut ids)?;
    ids.truncate(read);
    Some(ids)
}

/// `Some(false)` also for a device without an input.
fn input_running(device: u32) -> Option<bool> {
    if data_size(device, &INPUT_STREAMS)? == 0 {
        return Some(false);
    }
    let mut running = [0];
    (data(device, &RUNNING, &mut running)? == 1).then_some(running[0] != 0)
}

/// `AudioObjectPropertyAddress`
#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

impl Address {
    const fn new(selector: &[u8; 4], scope: &[u8; 4]) -> Self {
        Self {
            selector: u32::from_be_bytes(*selector),
            scope: u32::from_be_bytes(*scope),
            element: 0,
        }
    }
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}

fn data_size(object: u32, address: &Address) -> Option<u32> {
    let mut size = 0;
    // SAFETY: `address` and `size` outlive the call, and these properties take no qualifier.
    let status =
        unsafe { AudioObjectGetPropertyDataSize(object, address, 0, ptr::null(), &raw mut size) };
    (status == 0).then_some(size)
}

/// Fills `values` and returns how many were written.
fn data(object: u32, address: &Address, values: &mut [u32]) -> Option<usize> {
    let mut size = u32::try_from(size_of_val(values)).ok()?;
    // SAFETY: `values` is writable for `size` bytes, and CoreAudio writes at most that many.
    // `address` and `size` outlive the call, and these properties take no qualifier.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            address,
            0,
            ptr::null(),
            &raw mut size,
            values.as_mut_ptr().cast(),
        )
    };
    (status == 0).then_some(usize::try_from(size).ok()? / size_of::<u32>())
}
