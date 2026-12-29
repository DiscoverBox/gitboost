//! One local connection owns one plan. Dropping it also discards the task,
//! so neither raw command lines nor a persistent task database are needed.
use crate::{desktop::Desktop, models::NodeDefinition, usage};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

pub const SOCKET: &str = "control.sock";
pub use gitboost_core::{MAX_MIRRORS, Outcome};
const MAX_FRAME: usize = 16 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "decision",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Plan {
    Passthrough,
    Direct {
        task: String,
    },
    Accelerated {
        task: String,
        nodes: Vec<NodeDefinition>,
        discovered: bool,
        allow_direct: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attempt {
    pub task: String,
    pub number: u8,
    pub node_id: Option<String>,
    pub duration_ms: u64,
    pub outcome: Outcome,
    pub exit_code: i32,
    pub finished: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    PlanClone { repository: String },
    ReportAttempt(Attempt),
}

fn send(mut socket: &Socket, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    socket.write_all(&(bytes.len() as u32).to_be_bytes())?;
    socket.write_all(&bytes)
}

fn receive<T: DeserializeOwned>(mut socket: &Socket, idle: bool) -> io::Result<T> {
    let mut size = [0; 4];
    // Downloads have no wall-clock limit. Only wait indefinitely BETWEEN frames.
    loop {
        match socket.read_exact(&mut size[..1]) {
            Err(e)
                if idle
                    && matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
            {
                continue
            }
            result => {
                result?;
                break;
            }
        }
    }
    socket.read_exact(&mut size[1..])?;
    let length = u32::from_be_bytes(size) as usize;
    if length > MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    socket.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn request_plan(root: &Path, repository: String) -> io::Result<(Socket, Plan)> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.connect_timeout(
        &SockAddr::unix(root.join(SOCKET))?,
        Duration::from_millis(250),
    )?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    // Connected but no valid decision is different from an offline desktop.
    // An interrupted plan must not start a transfer via transparent passthrough.
    let plan = send(&socket, &Request::PlanClone { repository })
        .and_then(|_| receive(&socket, false))
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "未收到有效的克隆计划，请检查 GitBoost 和核心库状态。",
            )
        })?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    Ok((socket, plan))
}

pub fn report(socket: &Socket, attempt: Attempt) -> io::Result<bool> {
    send(socket, &Request::ReportAttempt(attempt))?;
    receive(socket, false)
}

fn serve(app: impl Desktop, socket: Socket, runtime: tokio::runtime::Handle) -> io::Result<()> {
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    let Request::PlanClone { repository } = receive(&socket, false)? else {
        return Ok(());
    };
    let decision_error = |error: String| {
        if let Some(core_error) = gitboost_core::load_error() {
            app.error(core_error);
        }
        io::Error::other(error)
    };
    let plan = runtime
        .block_on(app.core().plan_clone(&repository))
        .map_err(decision_error)?;
    send(&socket, &plan)?;
    let (id, nodes, discovered, direct) = match &plan {
        Plan::Passthrough => return Ok(()),
        Plan::Direct { task } => (task, &[][..], false, true),
        Plan::Accelerated {
            task,
            nodes,
            discovered,
            allow_direct,
        } => (task, nodes.as_slice(), *discovered, *allow_direct),
    };
    let mut total = 0u64;
    let mut next = 0;
    for number in 1..=MAX_MIRRORS as u8 + 1 {
        let Request::ReportAttempt(mut result) = receive(&socket, true)? else {
            break;
        };
        let node = nodes.get(next);
        if result.task != *id
            || result.number != number
            || result.node_id.as_ref() != node.map(|n| &n.id)
        {
            break;
        }
        total = total.saturating_add(result.duration_ms);
        let decision =
            gitboost_core::next_attempt(result.outcome, next, nodes.len(), discovered, direct)
                .map_err(decision_error)?;
        result.finished |= result.exit_code == 0 || decision.next.is_none();
        next = decision.next.unwrap_or(nodes.len());
        let proceed = app
            .core()
            .record_attempt(
                &repository,
                node,
                nodes.get(next),
                discovered,
                &result,
                total,
                decision,
            )
            .map_err(decision_error)?;
        if let Some(node) = node.filter(|_| decision.recheck && result.exit_code != 0) {
            usage::start_recheck(app.clone(), node.id.clone(), true);
        }
        if !proceed {
            app.usage_changed();
        }
        send(&socket, &proceed)?;
        if !proceed {
            break;
        }
    }
    Ok(())
}

pub fn start(app: impl Desktop) -> Result<(), String> {
    let path = app.core().trace_socket_path().with_file_name(SOCKET);
    usage::prepare_socket(&path)?;
    let listener = usage::bind_listener(&path).map_err(|e| format!("智能重试监听失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    restrict_socket(&path).map_err(|e| format!("无法保护控制连接：{e}"))?;
    let runtime = tokio::runtime::Handle::current();
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(64));
    std::thread::spawn(move || {
        while let Ok((socket, _)) = listener.accept() {
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let app = app.clone();
            let runtime = runtime.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                let _ = serve(app, socket, runtime);
            });
        }
    });
    Ok(())
}

#[cfg(windows)]
fn restrict_socket(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SetFileSecurityW,
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        },
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Protected DACL, full access only for the file owner.
    let mut descriptor = std::ptr::null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows_sys::core::w!("D:P(A;;GA;;;OW)"),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let ok = SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        );
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        if ok == 0 {
            return Err(error);
        }
    }
    Ok(())
}
