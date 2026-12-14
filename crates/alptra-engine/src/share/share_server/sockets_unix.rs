//! The listener and the discovery socket on Unix: the same shape as the Windows ones, through recvmsg.

use std::io;
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

/// A dual-stack listener on `port`. `loopback_only` (the tests) takes 127.0.0.1 alone. Edge restriction is a
/// Windows firewall notion and has nothing to set here.
pub fn listen(port: u16, _edge_restricted: bool, loopback_only: bool) -> io::Result<TcpListener> {
    if loopback_only {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)).into())?;
        socket.listen(16)?;
        return Ok(socket.into());
    }
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(16)?;
    Ok(socket.into())
}

/// The discovery port: shared, broadcasts taken, and each datagram's arrival recorded.
pub fn discovery(port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(not(target_os = "linux"))]
    socket.set_reuse_port(true)?;
    socket.set_broadcast(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    // Linux and macOS both turn the record on with IP_PKTINFO.
    let option = libc::IP_PKTINFO;
    let on: libc::c_int = 1;
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            option,
            (&on as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(socket.into())
}

/// What a datagram brought: its length, its sender, the local address it reached and the interface.
pub struct Arrival {
    pub length: usize,
    pub from: SocketAddr,
    pub local: Option<IpAddr>,
    pub interface: u32,
}

/// The next datagram, or None when `wait` passes first.
pub fn receive(socket: &UdpSocket, buffer: &mut [u8], wait: Duration) -> io::Result<Option<Arrival>> {
    let fd = socket.as_raw_fd();
    let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let ready = unsafe { libc::poll(&mut poll, 1, wait.as_millis().min(i32::MAX as u128) as i32) };
    if ready < 0 {
        return Err(io::Error::last_os_error());
    }
    if ready == 0 {
        return Ok(None);
    }

    let mut name: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut control = [0u64; 32];
    let mut data = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_name = (&mut name as *mut libc::sockaddr_storage).cast();
    message.msg_namelen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    message.msg_iov = &mut data;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of::<[u64; 32]>() as _;
    let received = unsafe { libc::recvmsg(fd, &mut message, 0) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    let from = socket_address(&name).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no sender address"))?;

    let (mut local, mut interface) = (None, 0);
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::IPPROTO_IP && (*header).cmsg_type == libc::IP_PKTINFO {
                let info = std::ptr::read_unaligned(libc::CMSG_DATA(header) as *const libc::in_pktinfo);
                local = Some(IpAddr::V4(Ipv4Addr::from(info.ipi_addr.s_addr.to_ne_bytes())));
                interface = info.ipi_ifindex as u32;
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    Ok(Some(Arrival { length: received as usize, from, local, interface }))
}

fn socket_address(name: &libc::sockaddr_storage) -> Option<SocketAddr> {
    unsafe {
        match name.ss_family as libc::c_int {
            libc::AF_INET => {
                let v4 = &*(name as *const _ as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes());
                Some(SocketAddr::from((ip, u16::from_be(v4.sin_port))))
            }
            libc::AF_INET6 => {
                let v6 = &*(name as *const _ as *const libc::sockaddr_in6);
                Some(SocketAddr::from((Ipv6Addr::from(v6.sin6_addr.s6_addr), u16::from_be(v6.sin6_port))))
            }
            _ => None,
        }
    }
}
