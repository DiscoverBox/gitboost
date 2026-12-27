use std::{
    io,
    path::Path,
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static CANCEL: AtomicBool = AtomicBool::new(false);
pub fn cancelled() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

pub struct Running {
    pub process: Child,
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
    #[cfg(unix)]
    foreground: Option<i32>,
}

impl Running {
    pub fn wait(&mut self) -> io::Result<i32> {
        use wait_timeout::ChildExt;
        while !cancelled() {
            if self
                .process
                .wait_timeout(Duration::from_millis(100))?
                .is_some()
            {
                break;
            }
        }
        // The parent can exit before git-remote-https or a credential helper.
        self.stop_tree()?;
        let status = self.process.wait()?;
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if matches!(status.signal(), Some(libc::SIGINT | libc::SIGTERM)) {
                CANCEL.store(true, Ordering::Relaxed)
            }
        }
        Ok(if cancelled() {
            130
        } else {
            status.code().unwrap_or(1)
        })
    }
}

#[cfg(unix)]
pub use unix::*;
#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, process::CommandExt},
    };

    extern "C" fn interrupt(_: i32) {
        CANCEL.store(true, Ordering::Relaxed)
    }

    pub fn handle_interrupts() -> Result<(), String> {
        unsafe {
            // Some test containers have no init process to reap orphaned helpers.
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
            for signal in [libc::SIGINT, libc::SIGTERM] {
                if libc::signal(signal, interrupt as *const () as libc::sighandler_t)
                    == libc::SIG_ERR
                {
                    return Err(io::Error::last_os_error().to_string());
                }
            }
        }
        Ok(())
    }

    pub fn spawn(cmd: &mut Command) -> io::Result<Running> {
        let process = cmd.process_group(0).spawn()?;
        // Keep interactive GitHub authentication usable with job control.
        let foreground = unsafe {
            let group = libc::tcgetpgrp(0);
            (group == libc::getpgrp() && libc::tcsetpgrp(0, process.id() as i32) == 0)
                .then_some(group)
        };
        Ok(Running {
            process,
            foreground,
        })
    }

    impl Running {
        pub(super) fn stop_tree(&mut self) -> io::Result<()> {
            let group = -(self.process.id() as i32);
            unsafe {
                if let Some(previous) = self.foreground {
                    let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                    libc::tcsetpgrp(0, previous);
                    libc::signal(libc::SIGTTOU, old);
                }
                if libc::kill(group, libc::SIGTERM) == 0 {
                    for i in 0..100 {
                        let _status = self.process.try_wait()?;
                        #[cfg(target_os = "linux")]
                        if _status.is_some() {
                            while libc::waitpid(group, std::ptr::null_mut(), libc::WNOHANG) > 0 {}
                        }
                        if libc::kill(group, 0) != 0 {
                            return Ok(());
                        }
                        if i == 10 {
                            libc::kill(group, libc::SIGKILL);
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    return Err(io::Error::other("Git 子进程组未退出"));
                }
            }
            Ok(())
        }
    }

    pub fn publish(from: &Path, to: &Path) -> io::Result<()> {
        let from = CString::new(from.as_os_str().as_bytes())?;
        let to = CString::new(to.as_os_str().as_bytes())?;
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
pub use windows::*;
#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    };
    use windows_sys::Win32::{
        Foundation::*,
        Storage::FileSystem::MoveFileW,
        System::{Console::*, Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
    };

    unsafe extern "system" fn interrupt(kind: u32) -> i32 {
        if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
            return 0;
        }
        CANCEL.store(true, Ordering::Relaxed);
        1
    }
    pub fn handle_interrupts() -> Result<(), String> {
        if unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    // Start suspended so no helper can escape before assignment to the job.
    pub fn spawn(cmd: &mut Command) -> io::Result<Running> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(handle);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const std::ffi::c_void,
                size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut process = cmd.creation_flags(CREATE_SUSPENDED).spawn()?;
            if AssignProcessToJobObject(handle, process.as_raw_handle()) == 0 {
                let error = io::Error::last_os_error();
                let _ = process.kill();
                let _ = process.wait();
                return Err(error);
            }
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut ok = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while ok != 0 {
                if entry.th32OwnerProcessID == process.id() {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if thread.is_null() {
                        break;
                    }
                    let thread = OwnedHandle::from_raw_handle(thread);
                    if ResumeThread(thread.as_raw_handle()) != u32::MAX {
                        return Ok(Running { process, job });
                    }
                    break;
                }
                ok = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            Err(io::Error::other("无法启动 Git 主线程"))
        }
    }

    impl Running {
        pub(super) fn stop_tree(&mut self) -> io::Result<()> {
            let handle = self.job.as_raw_handle();
            unsafe {
                TerminateJobObject(handle, 130);
                let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
                for _ in 0..100 {
                    if QueryInformationJobObject(
                        handle,
                        JobObjectBasicAccountingInformation,
                        &mut info as *mut _ as _,
                        size_of_val(&info) as u32,
                        std::ptr::null_mut(),
                    ) == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    if info.ActiveProcesses == 0 {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            Err(io::Error::other("Git 子进程未退出"))
        }
    }

    pub fn publish(from: &Path, to: &Path) -> io::Result<()> {
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let (from, to) = (wide(from), wide(to));
        for i in 0..5 {
            if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } != 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if i == 4 || !matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        unreachable!()
    }
}
