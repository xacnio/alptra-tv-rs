//! The listener and the discovery socket, with the Windows options the format relies on.

use std::io;
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::OnceLock;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use windows::core::PSTR;
use windows::Win32::System::IO::OVERLAPPED;
use windows::Win32::Networking::WinSock::{
    setsockopt, AF_INET, AF_INET6, LPWSAOVERLAPPED_COMPLETION_ROUTINE, SOCKADDR_IN, SOCKADDR_IN6, WSAIoctl, WSAPoll, CMSGHDR, IN_PKTINFO, IPPROTO_IP, IPPROTO_IPV6, IPV6_PROTECTION_LEVEL, IP_PKTINFO,
    LPFN_WSARECVMSG, POLLRDNORM, PROTECTION_LEVEL_EDGERESTRICTED, SIO_GET_EXTENSION_FUNCTION_POINTER, SOCKADDR,
    SOCKADDR_STORAGE, SOCKET, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, WSABUF, WSAID_WSARECVMSG, WSAMSG, WSAPOLLFD,
};

fn raw(socket: &impl AsRawSocket) -> SOCKET {
    SOCKET(socket.as_raw_socket() as usize)
}

fn set_int(socket: &impl AsRawSocket, level: i32, name: i32, value: i32) -> io::Result<()> {
    let result = unsafe { setsockopt(raw(socket), level, name, Some(&value.to_ne_bytes())) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A dual-stack listener on `port`, held exclusively; without the internet chosen,
/// nothing comes through edge traversal. `loopback_only` (the tests) takes 127.0.0.1 alone.
pub fn listen(port: u16, edge_restricted: bool, loopback_only: bool) -> io::Result<TcpListener> {
    if loopback_only {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        set_int(&socket, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, 1)?;
        socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)).into())?;
        socket.listen(16)?;
        return Ok(socket.into());
    }
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    set_int(&socket, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, 1)?;
    if edge_restricted {
        set_int(&socket, IPPROTO_IPV6.0, IPV6_PROTECTION_LEVEL, PROTECTION_LEVEL_EDGERESTRICTED as i32)?;
    }
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(16)?;
    Ok(socket.into())
}

/// The discovery port: shared, broadcasts taken, and each datagram's arrival recorded.
pub fn discovery(port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    set_int(&socket, IPPROTO_IP.0, IP_PKTINFO, 1)?;
    Ok(socket.into())
}

type ReceiveMessage = unsafe extern "system" fn(
    SOCKET,
    *mut WSAMSG,
    *mut u32,
    *mut OVERLAPPED,
    LPWSAOVERLAPPED_COMPLETION_ROUTINE,
) -> i32;

fn receive_message() -> io::Result<ReceiveMessage> {
    static FUNCTION: OnceLock<LPFN_WSARECVMSG> = OnceLock::new();
    let found = *FUNCTION.get_or_init(|| {
        let Ok(probe) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else { return None };
        let mut function: LPFN_WSARECVMSG = None;
        let mut returned = 0u32;
        let id = WSAID_WSARECVMSG;
        unsafe {
            WSAIoctl(
                raw(&probe),
                SIO_GET_EXTENSION_FUNCTION_POINTER,
                Some(&id as *const _ as *const _),
                size_of::<windows::core::GUID>() as u32,
                Some(&mut function as *mut _ as *mut _),
                size_of::<LPFN_WSARECVMSG>() as u32,
                &mut returned,
                None,
                None,
            );
        }
        function
    });
    found.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "WSARecvMsg is not available"))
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
    let mut poll = WSAPOLLFD { fd: raw(socket), events: POLLRDNORM, revents: Default::default() };
    let ready = unsafe { WSAPoll(&mut poll, 1, wait.as_millis() as i32) };
    if ready < 0 {
        return Err(io::Error::last_os_error());
    }
    if ready == 0 {
        return Ok(None);
    }

    let function = receive_message()?;
    let mut name = SOCKADDR_STORAGE::default();
    let mut control = [0u64; 32];
    let mut data = WSABUF { len: buffer.len() as u32, buf: PSTR(buffer.as_mut_ptr()) };
    let mut message = WSAMSG {
        name: &mut name as *mut _ as *mut SOCKADDR,
        namelen: size_of::<SOCKADDR_STORAGE>() as i32,
        lpBuffers: &mut data,
        dwBufferCount: 1,
        Control: WSABUF { len: size_of::<[u64; 32]>() as u32, buf: PSTR(control.as_mut_ptr() as *mut u8) },
        dwFlags: 0,
    };
    let mut received = 0u32;
    let result = unsafe { function(raw(socket), &mut message, &mut received, std::ptr::null_mut(), None) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let from = socket_address(&name).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no sender address"))?;

    let (mut local, mut interface) = (None, 0);
    // The control data: CMSGHDR records, each aligned to pointer size.
    let control_bytes =
        unsafe { std::slice::from_raw_parts(control.as_ptr() as *const u8, message.Control.len as usize) };
    let align = |n: usize| (n + size_of::<usize>() - 1) & !(size_of::<usize>() - 1);
    let mut at = 0;
    while at + size_of::<CMSGHDR>() <= control_bytes.len() {
        let header = unsafe { std::ptr::read_unaligned(control_bytes[at..].as_ptr() as *const CMSGHDR) };
        if header.cmsg_len < size_of::<CMSGHDR>() || at + header.cmsg_len > control_bytes.len() {
            break;
        }
        let body = at + align(size_of::<CMSGHDR>());
        if header.cmsg_level == IPPROTO_IP.0 && header.cmsg_type == IP_PKTINFO && body + size_of::<IN_PKTINFO>() <= control_bytes.len() {
            let info = unsafe { std::ptr::read_unaligned(control_bytes[body..].as_ptr() as *const IN_PKTINFO) };
            local = Some(IpAddr::V4(Ipv4Addr::from(unsafe { info.ipi_addr.S_un.S_addr }.to_ne_bytes())));
            interface = info.ipi_ifindex;
        }
        at += align(header.cmsg_len);
    }
    Ok(Some(Arrival { length: received as usize, from, local, interface }))
}

fn socket_address(name: &SOCKADDR_STORAGE) -> Option<SocketAddr> {
    unsafe {
        match name.ss_family {
            AF_INET => {
                let v4 = &*(name as *const _ as *const SOCKADDR_IN);
                let ip = Ipv4Addr::from(v4.sin_addr.S_un.S_addr.to_ne_bytes());
                Some(SocketAddr::from((ip, u16::from_be(v4.sin_port))))
            }
            AF_INET6 => {
                let v6 = &*(name as *const _ as *const SOCKADDR_IN6);
                Some(SocketAddr::from((Ipv6Addr::from(v6.sin6_addr.u.Byte), u16::from_be(v6.sin6_port))))
            }
            _ => None,
        }
    }
}
