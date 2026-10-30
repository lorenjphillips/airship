use super::{Error, Result};
use std::{
    io,
    path::PathBuf,
    pin::Pin,
    process::Stdio,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
};

pub struct SshRoute {
    pub executable: PathBuf,
    pub alias: String,
    pub options: Vec<String>,
    pub binary: String,
}

pub struct SshStream {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    errors: ChildStderr,
}

impl SshRoute {
    pub fn spawn(&self) -> Result<SshStream> {
        if !self.executable.is_absolute()
            || self.alias.is_empty()
            || self.alias.starts_with('-')
            || self
                .alias
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b == 0)
            || self.binary.is_empty()
            || self.binary.starts_with('~')
            || self.binary.contains(['\n', '\r', '\0'])
        {
            return Err(Error::Delegation);
        }
        if self
            .options
            .iter()
            .any(|option| option.contains(['\n', '\r', '\0']))
        {
            return Err(Error::Delegation);
        }
        let binary = format!("'{}'", self.binary.replace('\'', "'\\''"));
        let mut child = Command::new(&self.executable)
            .args(&self.options)
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-T",
                "--",
                &self.alias,
                &format!("{binary} _service-bridge"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().ok_or(Error::Identity)?;
        let output = child.stdout.take().ok_or(Error::Identity)?;
        let errors = child.stderr.take().ok_or(Error::Identity)?;
        Ok(SshStream {
            child,
            input,
            output,
            errors,
        })
    }
}

impl SshStream {
    fn drain_errors(&mut self, cx: &mut Context<'_>) {
        let mut bytes = [0; 4096];
        for _ in 0..16 {
            let mut buffer = ReadBuf::new(&mut bytes);
            match Pin::new(&mut self.errors).poll_read(cx, &mut buffer) {
                Poll::Ready(Ok(())) if !buffer.filled().is_empty() => {}
                _ => return,
            }
        }
        cx.waker().wake_by_ref();
    }

    pub fn process_id(&self) -> Option<u32> {
        self.child.id()
    }
}
impl AsyncRead for SshStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.drain_errors(cx);
        Pin::new(&mut self.output).poll_read(cx, buffer)
    }
}
impl AsyncWrite for SshStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.drain_errors(cx);
        Pin::new(&mut self.input).poll_write(cx, buffer)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_shutdown(cx)
    }
}
