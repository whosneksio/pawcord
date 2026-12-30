//! Sends connections to Discord's hosts to the proxy.
//!
//! `connect` only sees an address, not the name it came from. So the names of those hosts resolve to an
//! address nothing else uses, and `connect` recognizes it. The proxy learns the host from the TLS
//! handshake. The hosts of [`reports`] are not found at all.

use pawcord_hooks::{HookError, HookGuard};
use pawcord_plugin_api::hosts;
use pawcord_scanner::PeImage;
use windows::Win32::Networking::WinSock::{
    ADDRINFOA, AF_INET, AF_INET6, AI_ADDRCONFIG, AI_CANONNAME, AI_NUMERICHOST, AI_V4MAPPED,
    SOCKADDR, SOCKADDR_IN, SOCKET, WSAHOST_NOT_FOUND,
};
use windows::core::{PCSTR, s};

use crate::{Import, STATE, reports};

/// Loopback, so that even without the `connect` hook nothing could leave the computer.
const STAND_IN: [u8; 4] = [127, 77, 0, 1];
const STAND_IN_TEXT: PCSTR = s!("127.77.0.1");

type Connect = unsafe extern "system" fn(SOCKET, *const SOCKADDR, i32) -> i32;
type GetAddrInfo =
    unsafe extern "system" fn(PCSTR, PCSTR, *const ADDRINFOA, *mut *mut ADDRINFOA) -> i32;

static CONNECT: Import = Import::new("ws2_32.dll", "connect");
static GETADDRINFO: Import = Import::new("ws2_32.dll", "getaddrinfo");
pub static IMPORTS: [&Import; 2] = [&CONNECT, &GETADDRINFO];
static CONNECT_GUARD: HookGuard = HookGuard::new("connect");
static GETADDRINFO_GUARD: HookGuard = HookGuard::new("getaddrinfo");

pub fn install(image: &PeImage) -> Result<(), HookError> {
    // SAFETY: both detours have the signature of their function.
    unsafe {
        CONNECT.install(image, connect as *const ())?;
        GETADDRINFO.install(image, getaddrinfo as *const ())
    }
}

/// # Safety
/// As the real function.
unsafe extern "system" fn connect(socket: SOCKET, name: *const SOCKADDR, len: i32) -> i32 {
    // SAFETY: the type of this function.
    let real = unsafe { CONNECT.real::<Connect>() };
    // SAFETY: `name` has `len` bytes.
    let proxy = CONNECT_GUARD
        .run(|| unsafe { redirect(name, len) })
        .flatten();
    match proxy {
        // SAFETY: an address of our own that lives through the call.
        Some(proxy) => unsafe {
            real(
                socket,
                (&raw const proxy).cast(),
                size_of::<SOCKADDR_IN>() as i32,
            )
        },
        // SAFETY: the caller's own arguments.
        None => unsafe { real(socket, name, len) },
    }
}

/// # Safety
/// `name` must be null or have `len` bytes.
unsafe fn redirect(name: *const SOCKADDR, len: i32) -> Option<SOCKADDR_IN> {
    if name.is_null() || len < size_of::<SOCKADDR_IN>() as i32 {
        return None;
    }
    // SAFETY: long enough, and any bytes are a valid SOCKADDR_IN.
    let mut address = unsafe { name.cast::<SOCKADDR_IN>().read_unaligned() };
    // SAFETY: every field of this union is four plain bytes.
    let ip = unsafe { address.sin_addr.S_un.S_addr };
    if address.sin_family != AF_INET || ip.to_ne_bytes() != STAND_IN {
        return None;
    }
    address.sin_addr.S_un.S_addr = u32::from_ne_bytes([127, 0, 0, 1]);
    address.sin_port = STATE.get()?.settings.port.to_be();
    Some(address)
}

enum Answer {
    Proxy(ADDRINFOA),
    NotFound,
}

/// # Safety
/// As the real function.
unsafe extern "system" fn getaddrinfo(
    node: PCSTR,
    service: PCSTR,
    hints: *const ADDRINFOA,
    result: *mut *mut ADDRINFOA,
) -> i32 {
    // SAFETY: the type of this function.
    let real = unsafe { GETADDRINFO.real::<GetAddrInfo>() };
    let ours = GETADDRINFO_GUARD.run(|| {
        // SAFETY: null or a name with a zero at the end, as the real function wants.
        let host = (!node.is_null()).then(|| unsafe { node.as_bytes() })?;
        let host = std::str::from_utf8(host).ok()?;
        if reports::is_blocked(host) {
            tracing::info!(host, "NoTrack keeps a crash report here");
            return Some(Answer::NotFound);
        }
        if !hosts::is_routed(host) {
            return None;
        }
        tracing::info!(host, "through the proxy");
        // SAFETY: null or valid for the whole call.
        let hints = unsafe { hints.as_ref() }.copied().unwrap_or_default();
        Some(Answer::Proxy(hints))
    });
    let hints_now = match ours.flatten() {
        Some(Answer::Proxy(hints)) => hints,
        Some(Answer::NotFound) => return WSAHOST_NOT_FOUND.0,
        // SAFETY: the caller's own arguments.
        None => return unsafe { real(node, service, hints, result) },
    };
    if hints_now.ai_family == i32::from(AF_INET6.0) {
        // An IPv6 address would go around the proxy, and there is none to give.
        return WSAHOST_NOT_FOUND.0;
    }
    let hints = ADDRINFOA {
        ai_family: AF_INET.0.into(),
        ai_flags: (hints_now.ai_flags & !(AI_CANONNAME | AI_V4MAPPED | AI_ADDRCONFIG) as i32)
            | AI_NUMERICHOST as i32,
        ..hints_now
    };
    // The real function makes the list, so `freeaddrinfo` can take it apart.
    // SAFETY: the caller's arguments, but for a name and hints of our own that live through the call.
    unsafe { real(STAND_IN_TEXT, service, &hints, result) }
}
