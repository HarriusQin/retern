#[cfg(target_os = "macos")]
use std::os::fd::RawFd;
// OS hints only. Neither route messages nor local notifications establish
// peer identity or change the server address.
use std::{io, os::fd::AsRawFd, time::Duration};
use tokio::io::unix::AsyncFd;

pub(super) fn continuous() -> Option<Duration> {
    #[cfg(target_os = "linux")]
    let id = libc::CLOCK_BOOTTIME;
    #[cfg(not(target_os = "linux"))]
    let id = libc::CLOCK_MONOTONIC;
    let mut t = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes a timespec on success.
    unsafe {
        if libc::clock_gettime(id, t.as_mut_ptr()) != 0 {
            return None;
        }
        let t = t.assume_init();
        Some(Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
    }
}

pub(super) struct Changes(AsyncFd<Source>);
impl Changes {
    pub fn open() -> io::Result<Self> {
        Self::register(subscribe()?)
    }
    fn register(source: Source) -> io::Result<Self> {
        // SAFETY: Source owns one stable descriptor until after Tokio
        // deregisters it. We only ever read through its readiness guard.
        let fd = unsafe { AsyncFd::register_with_interest(source, tokio::io::Interest::READABLE) }?;
        Ok(Self(fd))
    }
    pub async fn changed(&self) -> io::Result<()> {
        let mut buf = [0u8; 4096];
        let mut any = false;
        loop {
            let mut guard = self.0.readable().await?;
            for _ in 0..32 {
                match guard.try_io(|fd| {
                    // SAFETY: live nonblocking descriptor, writable buffer.
                    let n =
                        unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                    if n < 0 {
                        Err(io::Error::last_os_error())
                    } else if n == 0 {
                        Err(io::ErrorKind::UnexpectedEof.into())
                    } else {
                        Ok(())
                    }
                }) {
                    Ok(Ok(())) => any = true,
                    Ok(Err(e)) => return Err(e),
                    Err(_) if any => return Ok(()),
                    Err(_) => break,
                }
            }
            if any {
                return Ok(());
            }
        }
    }
}
#[cfg(not(target_os = "macos"))]
type Source = std::os::fd::OwnedFd;
#[cfg(target_os = "linux")]
fn subscribe() -> io::Result<Source> {
    use std::os::fd::FromRawFd;
    // SAFETY: one owner from the successful socket call. The zeroed netlink
    // address is valid with kernel-assigned pid and only link/route groups.
    unsafe {
        let raw = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        );
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = Source::from_raw_fd(raw);
        let mut addr: libc::sockaddr_nl = std::mem::zeroed();
        addr.nl_family = libc::AF_NETLINK as _;
        addr.nl_groups = (libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE) as _;
        if libc::bind(
            raw,
            (&raw const addr).cast(),
            std::mem::size_of_val(&addr) as _,
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn notify_register_file_descriptor(
        name: *const libc::c_char,
        fd: *mut RawFd,
        flags: i32,
        token: *mut i32,
    ) -> u32;
    fn notify_cancel(token: i32) -> u32;
}
#[cfg(target_os = "macos")]
struct Source {
    fd: RawFd,
    token: i32,
}
#[cfg(target_os = "macos")]
impl AsRawFd for Source {
    fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}
#[cfg(target_os = "macos")]
impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: libnotify closes its descriptor when its unique token is cancelled.
        unsafe {
            notify_cancel(self.token);
        }
    }
}
#[cfg(target_os = "macos")]
fn subscribe() -> io::Result<Source> {
    named(c"com.apple.system.config.network_change")
}
#[cfg(target_os = "macos")]
fn named(name: &std::ffi::CStr) -> io::Result<Source> {
    let (mut fd, mut token) = (-1, -1);
    // SAFETY: documented kNotifySCNetworkChange and valid output pointers.
    unsafe {
        if notify_register_file_descriptor(name.as_ptr(), &mut fd, 0, &mut token) != 0 {
            return Err(io::Error::other("network notification unavailable"));
        }
        let source = Source { fd, token };
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0
            || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
            || libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(source)
    }
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn subscribe() -> io::Result<Source> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[tokio::test]
async fn os_subscription_and_continuous_clock_are_available() {
    let _watch = Changes::open().expect("OS network subscription");
    assert!(continuous().is_some());
}

// Exercise the real descriptor path during a long sleep without altering the
// host's routes, power or network configuration or posting a global OS event.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[tokio::test]
async fn descriptor_event_interrupts_a_long_retry_wait() {
    let mut retry = super::Recovery::new(Some(3600), Default::default());
    retry.policy.delay = 24000;
    #[cfg(target_os = "macos")]
    let post = {
        unsafe extern "C" {
            fn notify_post(name: *const libc::c_char) -> u32;
        }
        let key = c"self.tern.test.private.pathchange";
        retry.changes = Some(Changes::register(named(key).unwrap()).unwrap());
        move || {
            // SAFETY: the key is a static, NUL-terminated process-local name.
            assert_eq!(unsafe { notify_post(key.as_ptr()) }, 0);
        }
    };
    #[cfg(target_os = "linux")]
    let post = {
        let fd = retry.changes.as_ref().unwrap().0.as_raw_fd();
        move || {
            // SAFETY: send a read-only NLM_F_ACK request to the kernel on
            // this private route socket. No address, link or route changes.
            unsafe {
                let mut msg: libc::nlmsghdr = std::mem::zeroed();
                msg.nlmsg_len = std::mem::size_of_val(&msg) as _;
                msg.nlmsg_type = libc::NLMSG_NOOP as _;
                msg.nlmsg_flags = (libc::NLM_F_REQUEST | libc::NLM_F_ACK) as _;
                let mut kernel: libc::sockaddr_nl = std::mem::zeroed();
                kernel.nl_family = libc::AF_NETLINK as _;
                assert_eq!(
                    libc::sendto(
                        fd,
                        (&raw const msg).cast(),
                        msg.nlmsg_len as _,
                        0,
                        (&raw const kernel).cast(),
                        std::mem::size_of_val(&kernel) as _
                    ),
                    msg.nlmsg_len as isize
                );
            }
        }
    };
    let send = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        post();
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        let (_, result) = tokio::join!(send, retry.wait());
        result.unwrap();
        assert_eq!(retry.policy.delay, 500);
    })
    .await
    .unwrap();
}
