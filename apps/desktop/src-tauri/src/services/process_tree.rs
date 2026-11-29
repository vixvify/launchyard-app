use std::io::{self, Read};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub struct Job(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl Job {
    pub fn attach(child: &Child) -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // The job owns descendants spawned by npm, cmd.exe, and other launchers.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        if configured == 0
            || unsafe { AssignProcessToJobObject(handle.as_raw_handle(), child.as_raw_handle()) }
                == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    pub fn terminate(&self) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct ProcessTree {
    #[cfg(windows)]
    job: Option<std::sync::Arc<Job>>,
}

impl ProcessTree {
    pub fn attach(_child: &Child) -> Self {
        Self {
            #[cfg(windows)]
            job: Job::attach(_child).ok().map(std::sync::Arc::new),
        }
    }

    pub fn terminate(&self, child: &mut Child) -> std::io::Result<()> {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            return job.terminate();
        }

        if child.try_wait()?.is_some() {
            return Ok(());
        }
        let pid = child.id();
        let mut kill = if cfg!(windows) {
            let mut kill = Command::new("taskkill.exe");
            kill.args(["/PID", &pid.to_string(), "/T", "/F"]);
            kill
        } else {
            let mut kill = Command::new("kill");
            kill.args(["-KILL", "--", &format!("-{pid}")]);
            kill
        };
        configure_hidden(&mut kill);
        let output = kill.output()?;
        if output.status.success() || child.try_wait()?.is_some() {
            Ok(())
        } else {
            Err(std::io::Error::other(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ))
        }
    }
}

pub fn configure_hidden(_command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        _command.creation_flags(0x08000000);
    }
}

pub fn configure_service(command: &mut Command) {
    configure_hidden(command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

pub fn capture(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    configure_service(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let tree = ProcessTree::attach(&child);
    let stdout = drain_output(child.stdout.take().expect("piped stdout"));
    let stderr = drain_output(child.stderr.take().expect("piped stderr"));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            if tree.terminate(&mut child).is_ok() {
                let _ = child.wait();
            }
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Command timed out.",
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    drop(tree);
    let receive = |reader: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>| {
        reader.recv_timeout(Duration::from_secs(2)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "Process output stream did not close.",
            )
        })?
    };
    Ok(Output {
        status,
        stdout: receive(stdout)?,
        stderr: receive(stderr)?,
    })
}

fn drain_output(
    mut reader: impl Read + Send + 'static,
) -> std::sync::mpsc::Receiver<io::Result<Vec<u8>>> {
    const LIMIT: usize = 1024 * 1024;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = (|| {
            let mut buffer = [0; 8192];
            let mut tail = std::collections::VecDeque::new();
            loop {
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    return Ok(tail.into());
                }
                let excess: usize = (tail.len() + count).saturating_sub(LIMIT);
                tail.drain(..excess);
                tail.extend(&buffer[..count]);
            }
        })();
        let _ = send.send(result);
    });
    receive
}
