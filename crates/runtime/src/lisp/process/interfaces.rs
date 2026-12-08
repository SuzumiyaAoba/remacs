use super::{EvalResult, Interp, Value, socket_addr_value};
use crate::lisp::Argv;
use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

fn visit_interfaces(mut visit: impl FnMut(&CStr, &libc::ifaddrs)) {
    let mut list = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return;
    }
    let mut next = list;
    while let Some(entry) = unsafe { next.as_ref() } {
        if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
            visit(unsafe { CStr::from_ptr(entry.ifa_name) }, entry);
        }
        next = entry.ifa_next;
    }
    unsafe { libc::freeifaddrs(list) };
}

// BSD netmasks may omit trailing zero bytes and have an unset address
// family. Decode them using their interface's family and actual byte length.
unsafe fn ip_address(raw: *const libc::sockaddr, family: i32) -> Option<IpAddr> {
    if raw.is_null() {
        return None;
    }
    let offset = match family {
        libc::AF_INET => std::mem::offset_of!(libc::sockaddr_in, sin_addr),
        libc::AF_INET6 => std::mem::offset_of!(libc::sockaddr_in6, sin6_addr),
        _ => return None,
    };
    let size = if family == libc::AF_INET { 4 } else { 16 };
    #[cfg(target_vendor = "apple")]
    let size = size.min((unsafe { (*raw).sa_len } as usize).saturating_sub(offset));
    let mut bytes = [0; 16];
    if size > 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(raw.cast::<u8>().add(offset), bytes.as_mut_ptr(), size)
        };
    }
    Some(if family == libc::AF_INET {
        Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).into()
    } else {
        Ipv6Addr::from(bytes).into()
    })
}

fn ip_value(ip: IpAddr) -> Value {
    socket_addr_value(SocketAddr::new(ip, 0))
}

fn broadcast(address: IpAddr, netmask: IpAddr) -> Value {
    match (address, netmask) {
        (IpAddr::V4(ip), IpAddr::V4(mask)) => {
            ip_value(Ipv4Addr::from(u32::from(ip) | !u32::from(mask)).into())
        }
        (IpAddr::V6(ip), IpAddr::V6(mask)) => {
            ip_value(Ipv6Addr::from(u128::from(ip) | !u128::from(mask)).into())
        }
        _ => Value::Nil,
    }
}

pub(super) fn f_network_interface_list(i: &mut Interp, args: Argv) -> EvalResult {
    let full = args.first().is_some_and(Value::truthy);
    let ipv4 = i.q("ipv4");
    let ipv6 = i.q("ipv6");
    let family = match args.get(1) {
        None | Some(Value::Nil) => None,
        Some(Value::Sym(symbol)) if *symbol == ipv4 => Some(libc::AF_INET),
        Some(Value::Sym(symbol)) if *symbol == ipv6 => Some(libc::AF_INET6),
        _ => return Err(i.error("Unsupported address family")),
    };
    let mut result = Value::Nil;
    visit_interfaces(|name, entry| {
        let actual = unsafe { (*entry.ifa_addr).sa_family } as i32;
        if family.is_some_and(|family| actual != family) {
            return;
        }
        let Some(ip) = (unsafe { ip_address(entry.ifa_addr, actual) }) else {
            return;
        };
        let name = Value::string(name.to_string_lossy().as_ref());
        let item = if full {
            let mask = unsafe { ip_address(entry.ifa_netmask, actual) };
            Value::list(vec![
                name,
                ip_value(ip),
                mask.map_or(Value::Nil, |m| broadcast(ip, m)),
                mask.map_or(Value::Nil, ip_value),
            ])
        } else {
            Value::cons(name, ip_value(ip))
        };
        result = Value::cons(item, std::mem::replace(&mut result, Value::Nil));
    });
    Ok(result)
}

fn interface_flags(i: &mut Interp, mut flags: u32) -> Value {
    let mut result = Value::Nil;
    for &(bit, name) in &[
        (libc::IFF_UP, "up"),
        (libc::IFF_BROADCAST, "broadcast"),
        (libc::IFF_DEBUG, "debug"),
        (libc::IFF_LOOPBACK, "loopback"),
        (libc::IFF_POINTOPOINT, "pointopoint"),
        (libc::IFF_RUNNING, "running"),
        (libc::IFF_NOARP, "noarp"),
        (libc::IFF_PROMISC, "promisc"),
        (
            libc::IFF_NOTRAILERS,
            if cfg!(target_os = "macos") {
                "smart"
            } else {
                "notrailers"
            },
        ),
        (libc::IFF_ALLMULTI, "allmulti"),
        #[cfg(target_os = "linux")]
        (libc::IFF_MASTER, "master"),
        #[cfg(target_os = "linux")]
        (libc::IFF_SLAVE, "slave"),
        (libc::IFF_MULTICAST, "multicast"),
        #[cfg(target_vendor = "apple")]
        (libc::IFF_OACTIVE, "oactive"),
        #[cfg(target_vendor = "apple")]
        (libc::IFF_SIMPLEX, "simplex"),
        #[cfg(target_vendor = "apple")]
        (libc::IFF_LINK0, "link0"),
        #[cfg(target_vendor = "apple")]
        (libc::IFF_LINK1, "link1"),
        #[cfg(target_vendor = "apple")]
        (libc::IFF_LINK2, "link2"),
    ] {
        if flags & bit as u32 != 0 {
            flags &= !(bit as u32);
            result = Value::cons(Value::Sym(i.q(name)), result);
        }
    }
    while flags != 0 {
        result = Value::cons(Value::Int(i128::from(flags.trailing_zeros())), result);
        flags &= flags - 1;
    }
    result
}

#[cfg(target_vendor = "apple")]
unsafe fn link_address(raw: *const libc::sockaddr) -> Value {
    let link = raw.cast::<libc::sockaddr_dl>();
    let header = std::mem::offset_of!(libc::sockaddr_dl, sdl_data);
    let length = usize::from(unsafe { (*raw).sa_len });
    if length < header || unsafe { (*link).sdl_alen } != 6 {
        return Value::Nil;
    }
    let start = header + usize::from(unsafe { (*link).sdl_nlen });
    if start + 6 > length {
        return Value::Nil;
    }
    let octets = unsafe { std::slice::from_raw_parts(raw.cast::<u8>().add(start), 6) };
    Value::cons(
        Value::Int(libc::AF_LINK.into()),
        Value::vector(octets.iter().map(|&n| Value::Int(n.into())).collect()),
    )
}

pub(super) fn f_network_interface_info(i: &mut Interp, args: Argv) -> EvalResult {
    let Value::Str(name) = &args[0] else {
        return Err(i.wrong_type_mut("stringp", &args[0]));
    };
    let name = name.borrow().to_external_bytes();
    if name.len() >= libc::IFNAMSIZ {
        return Err(i.error("Interface name too long"));
    }
    let name = name.split(|&b| b == 0).next().unwrap_or_default();
    let mut flags = None;
    let (mut addr, mut bcast, mut mask, mut hw) = (Value::Nil, Value::Nil, Value::Nil, Value::Nil);
    visit_interfaces(|ifname, entry| {
        if ifname.to_bytes() != name {
            return;
        }
        flags.get_or_insert(entry.ifa_flags);
        let family = unsafe { (*entry.ifa_addr).sa_family } as i32;
        if family == libc::AF_INET && addr.is_nil() {
            addr = unsafe { ip_address(entry.ifa_addr, family) }.map_or(Value::Nil, ip_value);
            mask = unsafe { ip_address(entry.ifa_netmask, family) }.map_or(Value::Nil, ip_value);
            if entry.ifa_flags & libc::IFF_BROADCAST as u32 != 0 {
                bcast =
                    unsafe { ip_address(entry.ifa_dstaddr, family) }.map_or(Value::Nil, ip_value);
            }
        }
        #[cfg(target_vendor = "apple")]
        if family == libc::AF_LINK {
            hw = unsafe { link_address(entry.ifa_addr) };
        }
    });
    Ok(match flags {
        Some(flags) => Value::list(vec![addr, bcast, mask, hw, interface_flags(i, flags)]),
        None => Value::Nil,
    })
}
