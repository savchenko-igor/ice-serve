use std::{io, net::SocketAddr};

use mio::net::TcpListener;

pub(super) const REUSEPORT_SUPPORTED: bool = cfg!(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64"
    )
));

pub(super) fn bind(addr: SocketAddr, reuse_port: bool) -> io::Result<TcpListener> {
    if !reuse_port {
        return TcpListener::bind(addr);
    }
    let listener = sys::bind_reuseport(addr)?;
    listener.set_nonblocking(true)?;
    Ok(TcpListener::from_std(listener))
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64"
    )
))]
mod sys {
    use std::{
        ffi::{c_int, c_void},
        io,
        mem::size_of,
        net::{SocketAddr, TcpListener},
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
    };

    const AF_INET: c_int = 2;
    const AF_INET6: c_int = 10;
    const SOCK_STREAM: c_int = 1;
    const SOCK_CLOEXEC: c_int = 0o2_000_000;
    const SOL_SOCKET: c_int = 1;
    const SO_REUSEADDR: c_int = 2;
    const SO_REUSEPORT: c_int = 15;
    const BACKLOG: c_int = 1024;

    #[repr(C)]
    struct SockaddrIn {
        family: u16,
        port: u16,
        addr: [u8; 4],
        zero: [u8; 8],
    }

    #[repr(C)]
    struct SockaddrIn6 {
        family: u16,
        port: u16,
        flowinfo: u32,
        addr: [u8; 16],
        scope_id: u32,
    }

    unsafe extern "C" {
        fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
        fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
        fn bind(fd: c_int, addr: *const c_void, len: u32) -> c_int;
        fn listen(fd: c_int, backlog: c_int) -> c_int;
    }

    fn check(ret: c_int) -> io::Result<c_int> {
        if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(ret) }
    }

    pub fn bind_reuseport(addr: SocketAddr) -> io::Result<TcpListener> {
        let domain = if addr.is_ipv4() { AF_INET } else { AF_INET6 };

        let fd = unsafe { OwnedFd::from_raw_fd(check(socket(domain, SOCK_STREAM | SOCK_CLOEXEC, 0))?) };
        let raw = fd.as_raw_fd();

        let one: c_int = 1;
        for option in [SO_REUSEADDR, SO_REUSEPORT] {
            check(unsafe {
                setsockopt(raw, SOL_SOCKET, option, (&one as *const c_int).cast(), size_of::<c_int>() as u32)
            })?;
        }

        match addr {
            SocketAddr::V4(v4) => {
                let sa = SockaddrIn {
                    family: AF_INET as u16,
                    port: v4.port().to_be(),
                    addr: v4.ip().octets(),
                    zero: [0; 8],
                };
                check(unsafe { bind(raw, (&sa as *const SockaddrIn).cast(), size_of::<SockaddrIn>() as u32) })?;
            }
            SocketAddr::V6(v6) => {
                let sa = SockaddrIn6 {
                    family: AF_INET6 as u16,
                    port: v6.port().to_be(),
                    flowinfo: v6.flowinfo(),
                    addr: v6.ip().octets(),
                    scope_id: v6.scope_id(),
                };
                check(unsafe { bind(raw, (&sa as *const SockaddrIn6).cast(), size_of::<SockaddrIn6>() as u32) })?;
            }
        }

        check(unsafe { listen(raw, BACKLOG) })?;
        Ok(TcpListener::from(fd))
    }
}

#[cfg(not(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64"
    )
)))]
mod sys {
    use std::{io, net::{SocketAddr, TcpListener}};

    pub fn bind_reuseport(_addr: SocketAddr) -> io::Result<TcpListener> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "SO_REUSEPORT is not supported here"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_sockets_share_one_port() {
        if !REUSEPORT_SUPPORTED {
            return;
        }
        let first = bind("127.0.0.1:0".parse().unwrap(), true).unwrap();
        let addr = first.local_addr().unwrap();
        let second = bind(addr, true).expect("second SO_REUSEPORT socket on the same port");
        assert_eq!(second.local_addr().unwrap(), addr);

        assert!(bind(addr, false).is_err());

        let v6 = bind("[::1]:0".parse().unwrap(), true);
        if let Ok(v6) = v6 {
            assert!(bind(v6.local_addr().unwrap(), true).is_ok());
        }
    }
}
