use anyhow::{Result, ensure};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{BufRead, BufReader, Read, Write};
use tokio::sync::mpsc::{self, Receiver};

pub struct Pty {
    pub input: Box<dyn Write + Send>,
    pub output: Receiver<std::io::Result<Vec<u8>>>,
    pub master: Box<dyn MasterPty + Send>,
    pub child: Box<dyn Child + Send + Sync>,
}
pub fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: cols * 8,
        pixel_height: rows * 16,
    }
}
impl Pty {
    pub fn new(command: &[String]) -> Result<Self> {
        let pair = native_pty_system().openpty(size(96, 24))?;
        let fixture = command.is_empty();
        let mut cmd = if fixture {
            let mut c = CommandBuilder::new(std::env::current_exe()?);
            c.arg("fixture");
            c
        } else {
            let mut c = CommandBuilder::new(&command[0]);
            c.args(&command[1..]);
            c
        };
        cmd.cwd(std::env::current_dir()?);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let mut read = BufReader::new(pair.master.try_clone_reader()?);
        let input = pair.master.take_writer()?;
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let (tx, output) = mpsc::channel(8);
        std::thread::spawn(move || {
            // One scratch read buffer per PTY. Queue only bytes actually read.
            let mut chunk = [0u8; 16384];
            loop {
                let mut data = vec![];
                let result = if fixture {
                    read.read_until(0, &mut data)
                } else {
                    read.read(&mut chunk)
                };
                match result {
                    Ok(0) => break,
                    Ok(n) => {
                        if fixture {
                            data.truncate(n - 1);
                        } else {
                            data.extend_from_slice(&chunk[..n]);
                        }
                        if tx.blocking_send(Ok(data)).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                    Err(e) => {
                        let _ = tx.blocking_send(Err(e));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            input,
            output,
            master: pair.master,
            child,
        })
    }
}
impl Drop for Pty {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
pub const COUNT: u64 = 180;
/// NUL separates synthetic PTY writes for reproducible frame boundaries.
/// The live PTY path never interprets NUL.
pub fn fixture() -> Result<()> {
    let mut out = std::io::stdout().lock();
    for i in 1..=COUNT {
        match i {
            1 => write!(
                out,
                "\x1b[2J\x1b[HTern  终端 e\u{301}  \x1b[1;38;2;100;200;80mready\x1b[0m"
            )?,
            2..=40 => write!(
                out,
                "\x1b[2;1Hprogress {i:03}  \x1b[{}m●\x1b[0m\x1b[4;10H{}",
                31 + i % 6,
                if i % 2 == 0 { "X" } else { " " }
            )?,
            41..=100 => write!(out, "\r\nlog {i:03} 任务完成  {}", "abc".repeat(12))?,
            101 => write!(out, "\x1b[?1049h\x1b[2J\x1b[H")?,
            102 => {
                for r in 1..=23 {
                    write!(out, "\x1b[{r};1H{:02} {}", r, "0123456789".repeat(8))?
                }
            }
            103..=139 => write!(out, "\x1b[{};8H\x1b[{}m日\x1b[0m", i % 22 + 1, 31 + i % 7)?,
            140 => write!(out, "\x1b[?1049l")?,
            141..=179 => write!(out, "\x1b[24;1Hphase {i} ◇")?,
            _ => write!(out, "\x1b[24;1Hdone {i} ✓")?,
        }
        out.write_all(&[0])?;
    }
    out.flush()?;
    Ok(())
}

/// Give the SSH benchmark the same PTY geometry, command and environment.
pub async fn raw(command: &[String]) -> Result<()> {
    let mut p = Pty::new(command)?;
    // Keep the writer inside Pty. Its destructor sends LF+EOF, so it must
    // run only after the child has exited, even if the SSH client disappears.
    let (tx, mut rx) = mpsc::channel(8);
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n) = std::io::stdin().read(&mut buf) {
            if n == 0 || tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    loop {
        tokio::select! {
            data = p.output.recv() => {
                let Some(data)=data else{break};
                let mut out = std::io::stdout().lock();
                out.write_all(&data?)?;
                out.flush()?;
            }
            input = rx.recv() => {
                let Some(bytes)=input else{anyhow::bail!("SSH stdin disconnected")};
                p.input.write_all(&bytes)?;
            }
        }
    }
    ensure!(p.child.wait()?.success(), "PTY failed");
    Ok(())
}
