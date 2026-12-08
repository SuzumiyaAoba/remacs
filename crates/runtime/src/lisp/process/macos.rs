//! Native Darwin process metadata and pseudo-terminal control.
use super::{EvalResult, Interp, Value, q_symv};
use std::os::fd::RawFd;

pub(super) fn terminal_signal_character(fd: RawFd, signal: libc::c_int) -> Option<u8> {
    let index = match signal {
        libc::SIGINT => libc::VINTR,
        libc::SIGQUIT => libc::VQUIT,
        libc::SIGTSTP => libc::VSUSP,
        _ => return None,
    };
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
        return None;
    }
    let byte = unsafe { termios.assume_init() }.c_cc[index];
    (byte != libc::_POSIX_VDISABLE).then_some(byte)
}

#[repr(C)]
struct ProcessInfo {
    flags: u64,
    user_ns: u64,
    system_ns: u64,
    pageins: u64,
    virtual_size: u64,
    resident_size: u64,
    start_sec: i64,
    start_usec: i64,
    euid: u32,
    egid: u32,
    ppid: i32,
    pgrp: i32,
    tpgid: i32,
    nice: i32,
    thcount: i32,
    state: [u8; 8],
    comm: [u8; 4096],
    user: [u8; 256],
    group: [u8; 256],
    tty: [u8; 1024],
}

unsafe extern "C" {
    fn remacs_macos_system_processes(pids: *mut i32, capacity: usize) -> usize;
    fn remacs_macos_process_attributes(
        pid: i32,
        out: *mut ProcessInfo,
        out_size: usize,
        args: *mut u8,
        args_size: usize,
    ) -> i32;
}

fn c_string_bytes(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    &bytes[..end]
}

fn string(bytes: &[u8]) -> Value {
    Value::string(super::decode(c_string_bytes(bytes)))
}

fn locale_string(i: &mut Interp, bytes: &[u8]) -> EvalResult {
    crate::lisp::builtins::misc::decode_locale_bytes(i, c_string_bytes(bytes))
}

fn process_time(nanoseconds: i128, list: bool, frequency: i128) -> Value {
    if list {
        crate::lisp::builtins::misc::ns_to_lisp_time(nanoseconds)
    } else {
        let ticks = nanoseconds.div_euclid(1_000_000_000 / frequency);
        Value::cons(Value::integer(ticks), Value::Int(frequency))
    }
}

pub(super) fn process_attributes(i: &mut Interp, pid: i32) -> EvalResult {
    // The C ABI struct contains only integers and byte arrays; all-zero is valid.
    let mut info: ProcessInfo = unsafe { std::mem::zeroed() };
    // KERN_PROCARGS2 can return up to the host's argument limit.
    let arg_max = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
    let capacity = usize::try_from(arg_max)
        .ok()
        .filter(|size| *size > 0)
        .unwrap_or(262_144);
    let mut args = vec![0u8; capacity];
    if unsafe {
        remacs_macos_process_attributes(
            pid,
            &mut info,
            std::mem::size_of::<ProcessInfo>(),
            args.as_mut_ptr(),
            args.len(),
        )
    } == 0
    {
        return Ok(Value::Nil);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_micros() as i128 * 1000)
        .unwrap_or(0);
    let start = i128::from(info.start_sec) * 1_000_000_000 + i128::from(info.start_usec) * 1000;
    let mut attributes = Vec::new();
    if info.flags & 32 != 0 {
        let arguments = locale_string(i, &args)?;
        attributes.push(Value::cons(q_symv(i, "args"), arguments));
    }
    let command_name = locale_string(i, &info.comm)?;
    let time_list = crate::lisp::builtins::misc::current_time_list(i);
    let wall_time = |ns| process_time(ns, time_list, 1_000_000);
    let cpu_time = |ns| process_time(ns, time_list, 1_000_000_000);
    let mut add = |key: &str, value: Value| attributes.push(Value::cons(q_symv(i, key), value));
    if info.flags & 16 != 0 {
        add("thcount", Value::Int(i128::from(info.thcount)));
        add("rss", Value::integer(i128::from(info.resident_size / 1024)));
        add(
            "vsize",
            Value::integer(i128::from(info.virtual_size / 1024)),
        );
    }
    add("etime", wall_time(now - start));
    add("start", wall_time(start));
    add("nice", Value::Int(i128::from(info.nice)));
    if info.flags & 8 != 0 {
        add("majflt", Value::integer(i128::from(info.pageins)));
        add(
            "time",
            cpu_time(i128::from(info.user_ns) + i128::from(info.system_ns)),
        );
        add("stime", cpu_time(i128::from(info.system_ns)));
        add("utime", cpu_time(i128::from(info.user_ns)));
    }
    add("tpgid", Value::Int(i128::from(info.tpgid)));
    if info.flags & 64 != 0 {
        add("ttname", string(&info.tty));
    }
    add("pgrp", Value::Int(i128::from(info.pgrp)));
    add("ppid", Value::Int(i128::from(info.ppid)));
    add("state", string(&info.state));
    add("comm", command_name);
    if info.flags & 4 != 0 {
        add("group", string(&info.group));
    }
    add("egid", Value::Int(i128::from(info.egid)));
    if info.flags & 2 != 0 {
        add("user", string(&info.user));
    }
    add("euid", Value::Int(i128::from(info.euid)));
    Ok(Value::list(attributes))
}

pub(super) fn list_system_processes() -> EvalResult {
    let estimate = unsafe { remacs_macos_system_processes(std::ptr::null_mut(), 0) };
    if estimate == 0 {
        return Ok(Value::Nil);
    }
    // Processes can start between estimating the size and fetching the
    // snapshot. Leave room for growth and retry only on buffer exhaustion.
    let mut capacity = estimate.saturating_add(estimate / 8).saturating_add(16);
    for _ in 0..4 {
        let mut pids = vec![0i32; capacity];
        let count = unsafe { remacs_macos_system_processes(pids.as_mut_ptr(), pids.len()) };
        if count != usize::MAX {
            pids.truncate(count);
            return Ok(Value::list(
                pids.into_iter()
                    .map(|pid| Value::Int(i128::from(pid)))
                    .collect(),
            ));
        }
        let Some(next) = capacity.checked_mul(2) else {
            break;
        };
        capacity = next;
    }
    Ok(Value::Nil)
}
