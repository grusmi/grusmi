use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::ptr;

const PAGE: usize = 4096;
pub const GATE: usize = 0x8_0000;
pub const FLOOR: usize = 0x10_0000;
const F_SETSIG: libc::c_int = 10;
pub const THREAD: libc::c_int =
    libc::CLONE_THREAD | libc::CLONE_VM | libc::CLONE_FS | libc::CLONE_FILES | libc::CLONE_SIGHAND;
const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1;

fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

pub fn reserve_the_gate() -> io::Result<()> {
    let page = unsafe {
        libc::mmap(
            GATE as *mut libc::c_void,
            PAGE,
            libc::PROT_READ,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if page == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    if page as usize != GATE {
        return Err(io::Error::other("the kernel chose another address"));
    }
    Ok(())
}

pub fn execute(image: BorrowedFd<'_>, name: &CStr) -> io::Error {
    let arguments = [name.as_ptr(), ptr::null()];
    let environment: [*const libc::c_char; 1] = [ptr::null()];
    unsafe {
        libc::syscall(
            libc::SYS_execveat,
            image.as_raw_fd(),
            GATE,
            arguments.as_ptr(),
            environment.as_ptr(),
            libc::AT_EMPTY_PATH,
        );
    }
    io::Error::last_os_error()
}

pub fn try_execute(path: &CStr) -> io::Error {
    let arguments = [path.as_ptr(), ptr::null()];
    let environment: [*const libc::c_char; 1] = [ptr::null()];
    unsafe {
        libc::syscall(
            libc::SYS_execveat,
            libc::AT_FDCWD,
            path.as_ptr(),
            arguments.as_ptr(),
            environment.as_ptr(),
            0,
        );
    }
    io::Error::last_os_error()
}

pub fn try_execute_through_the_gate(directory: i32) -> io::Error {
    let nothing: [*const libc::c_char; 1] = [ptr::null()];
    unsafe {
        libc::syscall(
            libc::SYS_execveat,
            directory,
            GATE,
            nothing.as_ptr(),
            nothing.as_ptr(),
            libc::AT_EMPTY_PATH,
        );
    }
    io::Error::last_os_error()
}

fn try_map(address: usize, length: usize, extra: libc::c_int) -> io::Result<()> {
    let page = unsafe {
        libc::mmap(
            address as *mut libc::c_void,
            length,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | extra,
            -1,
            0,
        )
    };
    if page == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    unsafe { libc::munmap(page, length) };
    Ok(())
}

fn try_move(flags: libc::c_int) -> io::Result<()> {
    let page = map_page(libc::PROT_READ | libc::PROT_WRITE)?;
    let moved = unsafe {
        libc::syscall(
            libc::SYS_mremap,
            page,
            PAGE,
            PAGE,
            libc::MREMAP_MAYMOVE | flags,
            GATE,
        )
    };
    let outcome = checked(moved).map(drop);
    unsafe {
        if outcome.is_ok() {
            libc::munmap(moved as *mut libc::c_void, PAGE);
        }
        libc::munmap(page, PAGE);
    }
    outcome
}

#[cfg(target_arch = "x86_64")]
fn try_place_vdso() -> io::Result<()> {
    const ARCH_MAP_VDSO_64: libc::c_int = 0x2003;
    checked(unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_MAP_VDSO_64, GATE) }).map(drop)
}

#[cfg(not(target_arch = "x86_64"))]
fn try_place_vdso() -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}

pub fn try_reach_the_gate() -> Vec<io::Result<()>> {
    vec![
        try_map(GATE, PAGE, 0),
        try_map(GATE, PAGE, libc::MAP_FIXED),
        try_map(0, FLOOR, libc::MAP_FIXED),
        try_map(0, FLOOR, libc::MAP_FIXED_NOREPLACE),
        try_map(FLOOR, PAGE, libc::MAP_GROWSDOWN),
        try_map(0, PAGE, libc::MAP_GROWSDOWN),
        try_move(libc::MREMAP_FIXED),
        try_move(libc::MREMAP_DONTUNMAP),
        try_place_vdso(),
    ]
}

pub fn close_on_exec_from(first: u32) -> io::Result<()> {
    let result = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    checked(result).map(drop)
}

pub fn is_open(descriptor: u32) -> bool {
    unsafe { libc::fcntl(descriptor.cast_signed(), libc::F_GETFD) >= 0 }
}

pub fn try_io_uring() -> io::Result<()> {
    let mut parameters = [0u8; 120];
    let ring =
        checked(unsafe { libc::syscall(libc::SYS_io_uring_setup, 1, parameters.as_mut_ptr()) })?;
    unsafe { libc::close(ring as libc::c_int) };
    Ok(())
}

pub fn try_trace_me() -> io::Result<()> {
    let nothing = ptr::null_mut::<libc::c_void>();
    let result =
        unsafe { libc::syscall(libc::SYS_ptrace, libc::PTRACE_TRACEME, 0, nothing, nothing) };
    checked(result).map(drop)
}

pub fn try_fork() -> io::Result<()> {
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(io::Error::last_os_error());
    }
    if child == 0 {
        unsafe { libc::_exit(0) };
    }
    unsafe { libc::waitpid(child, ptr::null_mut(), 0) };
    Ok(())
}

pub fn try_clone_process() -> io::Result<()> {
    let child = checked(unsafe { libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0) })?;
    if child == 0 {
        unsafe { libc::_exit(0) };
    }
    unsafe { libc::waitpid(child as libc::pid_t, ptr::null_mut(), 0) };
    Ok(())
}

pub fn try_thread_without(shared: libc::c_int) -> io::Result<()> {
    let never_accepted = libc::CLONE_NEWNS | libc::CLONE_NEWPID;
    let flags = (THREAD & !shared) | never_accepted;
    checked(unsafe { libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0) }).map(drop)
}

pub fn unshare_user_and_mounts() -> io::Result<()> {
    let result = unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) };
    checked(result.into()).map(drop)
}

pub fn landlock_abi() -> io::Result<u32> {
    let attributes = ptr::null::<libc::c_void>();
    let version = checked(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            attributes,
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    })?;
    u32::try_from(version).map_err(io::Error::other)
}

pub fn make_read_only(tree: impl AsFd) -> io::Result<()> {
    let attributes = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_RDONLY
            | libc::MOUNT_ATTR_NOSUID
            | libc::MOUNT_ATTR_NODEV
            | libc::MOUNT_ATTR_NOEXEC,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    let result = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_fd().as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | libc::AT_RECURSIVE,
            &raw const attributes,
            size_of::<libc::mount_attr>(),
        )
    };
    checked(result).map(drop)
}

pub fn try_limit(pid: u32) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 1,
        rlim_max: 1,
    };
    let previous = ptr::null_mut::<libc::rlimit>();
    let result = unsafe {
        libc::syscall(
            libc::SYS_prlimit64,
            pid,
            libc::RLIMIT_NOFILE,
            &raw const limit,
            previous,
        )
    };
    checked(result).map(drop)
}

pub fn try_outlive_the_parent() -> io::Result<()> {
    checked(unsafe { libc::syscall(libc::SYS_prctl, libc::PR_SET_PDEATHSIG, 0, 0, 0, 0) }).map(drop)
}

pub fn try_other_ioctl(descriptor: BorrowedFd<'_>) -> io::Result<()> {
    let off: libc::c_int = 0;
    let result = unsafe {
        libc::syscall(
            libc::SYS_ioctl,
            descriptor.as_raw_fd(),
            libc::FIOASYNC,
            &raw const off,
        )
    };
    checked(result).map(drop)
}

#[cfg(target_arch = "x86_64")]
pub fn call_as_a_32_bit_program() {
    const GETPID: u32 = 20;
    unsafe { std::arch::asm!("int 0x80", inlateout("eax") GETPID => _) };
}

#[cfg(not(target_arch = "x86_64"))]
pub fn call_as_a_32_bit_program() {}

pub fn try_signal_thread(pid: u32) -> io::Result<()> {
    checked(unsafe { libc::syscall(libc::SYS_tgkill, pid, pid, libc::SIGKILL) }).map(drop)
}

pub fn try_signal_when_readable(descriptor: BorrowedFd<'_>, pid: u32) -> io::Result<()> {
    for (command, argument) in [
        (libc::F_SETOWN, pid.cast_signed()),
        (F_SETSIG, libc::SIGKILL),
        (libc::F_SETFL, libc::O_ASYNC),
    ] {
        let result = unsafe { libc::fcntl(descriptor.as_raw_fd(), command, argument) };
        checked(result.into())?;
    }
    Ok(())
}

fn map_page(protection: libc::c_int) -> io::Result<*mut libc::c_void> {
    let page = unsafe {
        libc::mmap(
            ptr::null_mut(),
            PAGE,
            protection,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if page == libc::MAP_FAILED {
        Err(io::Error::last_os_error())
    } else {
        Ok(page)
    }
}

pub fn try_executable_mapping() -> io::Result<()> {
    let page = map_page(libc::PROT_READ | libc::PROT_EXEC)?;
    unsafe { libc::munmap(page, PAGE) };
    Ok(())
}

pub fn try_executable_protection() -> io::Result<()> {
    let page = map_page(libc::PROT_READ | libc::PROT_WRITE)?;
    let result = unsafe { libc::mprotect(page, PAGE, libc::PROT_READ | libc::PROT_EXEC) };
    let outcome = checked(result.into()).map(drop);
    unsafe { libc::munmap(page, PAGE) };
    outcome
}
