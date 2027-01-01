//! A named PTY belongs to the host, independently of its local and remote displays.
use super::*;
use std::{
    io::IsTerminal,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
    sync::{oneshot, watch},
};

mod broker;
pub(crate) use broker::run as network;
mod display;
mod hub;
mod protocol;
mod transport;

const ALPN: &[u8] = b"retern-share/1";
const LOCAL: u8 = b'@';
const MAX_VIEWS: usize = 32;
type Token = [u8; 16];

fn address(s: &str) -> Result<SocketAddr> {
    if let Some(port) = s.strip_prefix("localhost:") {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port.parse()?)));
    }
    s.parse().context("expected IP:PORT or localhost:PORT")
}
fn valid_name(name: &str) -> Result<()> {
    ensure!(
        !name.starts_with('-')
            && (1..=40).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "invalid session or host name"
    );
    Ok(())
}
fn same_user(stream: &UnixStream) -> bool {
    // SAFETY: geteuid has no preconditions.
    stream
        .peer_cred()
        .is_ok_and(|p| p.uid() == unsafe { libc::geteuid() })
}
async fn socket(name: &str) -> Result<UnixStream> {
    let stream = UnixStream::connect(relay::path(name)?)
        .await
        .context("no local workspace")?;
    ensure!(same_user(&stream), "workspace owner");
    Ok(stream)
}
async fn local_request(name: &str, msg: &str) -> Result<UnixStream> {
    ensure!(msg.len() <= 256, "command too long");
    let mut s = socket(name).await?;
    let mut buf = vec![LOCAL];
    buf.extend((msg.len() as u16).to_be_bytes());
    buf.extend(msg.as_bytes());
    s.write_all(&buf).await?;
    Ok(s)
}
async fn admin(name: &str, msg: &str) -> Result<String> {
    timeout(HANDSHAKE, async {
        let mut sock = local_request(name, msg).await?;
        let code = sock.read_u8().await?;
        let mut text = String::new();
        sock.take(16384).read_to_string(&mut text).await?;
        ensure!(code == b'Y', "{text}");
        Ok(text)
    })
    .await?
}
async fn list() -> Result<()> {
    let mut names = vec![];
    for entry in std::fs::read_dir(relay::path("ls")?.parent().unwrap())? {
        let file = entry?.file_name();
        if let Some(name) = file.to_str().and_then(|s| s.strip_suffix(".sock"))
            && valid_name(name).is_ok()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    for name in names {
        if let Ok(Ok(line)) =
            timeout(Duration::from_millis(300), relay::inspect(&name, false)).await
        {
            println!("{name} {}", line.trim_end());
        }
    }
    Ok(())
}

fn peer(args: &[String]) -> Result<()> {
    let store = Store::load()?;
    match args {
        [add, key, addr, pin] if add == "add" => {
            valid_name(key)?;
            let dest = store.alias(key)?;
            let server: Pin = pin.parse()?;
            let addr = address(addr)?;
            ensure!(
                !addr.ip().is_unspecified() && addr.port() != 0,
                "invalid remote address"
            );
            store.write(&dest, format!("{addr} {server}").as_bytes(), false)?;
            println!("{key} {addr}");
        }
        [remove, key] if remove == "remove" => {
            std::fs::remove_file(store.alias(key)?)?;
        }
        _ => bail!("peer add HOST IP:PORT SERVER_PIN | peer remove HOST"),
    }
    Ok(())
}

struct Options {
    name: String,
    detach: bool,
    listen: Option<SocketAddr>,
    program: Vec<String>,
}
fn options(args: &[String]) -> Result<Options> {
    let (name, mut rest) = args
        .split_first()
        .context("expected NAME [-d] [--listen IP:PORT] [-- COMMAND ...]")?;
    valid_name(name)?;
    let mut listen = None;
    let mut detach = false;
    let mut program = vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned())];
    while !rest.is_empty() {
        match rest {
            [flag, tail @ ..] if flag == "-d" || flag == "--detach" => {
                detach = true;
                rest = tail;
            }
            [flag, addr, tail @ ..] if flag == "--listen" && listen.is_none() => {
                listen = Some(address(addr)?);
                rest = tail;
            }
            [sep, cmd @ ..] if sep == "--" && !cmd.is_empty() => {
                program = cmd.to_vec();
                break;
            }
            _ => bail!("expected NAME [-d] [--listen IP:PORT] [-- COMMAND ...]"),
        }
    }
    Ok(Options {
        name: name.clone(),
        detach,
        listen,
        program,
    })
}

async fn launch(role: &'static str, args: &[String]) -> Result<String> {
    let args = args.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(role)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe. The host must outlive the launching TTY.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut line,
        )?;
        if !line.starts_with("READY ") {
            let _ = child.wait();
            bail!("workspace startup failed: {}", line.trim());
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(line)
    })
    .await?
}

async fn create(args: &[String]) -> Result<()> {
    let opts = options(args)?;
    let line = launch("__workspace", args).await?;
    print!("{line}");
    if !opts.detach && std::io::stdin().is_terminal() {
        display::attach(&opts.name, b'A', false).await?;
    }
    Ok(())
}
pub(crate) async fn host(args: &[String], background: bool) -> Result<()> {
    let start = async {
        let opts = options(args)?;
        let (bound, listener) = relay::bind(&opts.name)?;
        let mut hub = hub::Hub::new(&opts.name)?;
        if let Some(addr) = opts.listen {
            hub.listen(addr).await?;
        }
        let session = Session::create(&opts.program)?;
        Ok::<_, anyhow::Error>((bound, listener, hub, session))
    }
    .await;
    if background && let Err(e) = &start {
        println!("ERROR {e:#}");
    }
    let (_bound, listener, hub, session) = start?;
    println!("READY {} {}", hub.name, hub.info());
    std::io::stdout().flush()?;
    hub.run(listener, session).await
}
pub(crate) async fn command(op: &str, rest: &[String]) -> Result<()> {
    match (op, rest) {
        ("new", _) => create(rest).await,
        ("ls", []) => list().await,
        ("status", [target]) => {
            let (alias, name) = target.split_once(':').context("expected HOST:NAME")?;
            valid_name(name)?;
            timeout(HANDSHAKE, broker::Remote::load(alias)?.status(name)).await?
        }
        ("peer", _) => peer(rest),
        ("attach" | "takeover", [target, opts @ ..]) => {
            let mut watch = false;
            let mut mode = if op == "takeover" { b'T' } else { b'A' };
            for arg in opts {
                match arg.as_str() {
                    "--readonly" if mode == b'A' => mode = b'R',
                    "--watch" if !watch => watch = true,
                    _ => bail!("expected [--readonly] [--watch]"),
                }
            }
            if !target.contains(':') {
                valid_name(target)?;
                let info = timeout(HANDSHAKE, relay::inspect(target, false)).await??;
                if info.contains(" port=") {
                    ensure!(mode == b'A', "legacy session supports one writer only");
                    return relay::frontend(if watch { "watch" } else { "join" }, target, None)
                        .await;
                }
                ensure!(info.contains(" listen="), "unsupported session");
            }
            display::attach(target, mode, watch).await
        }
        ("stop" | "devices" | "unshare", [_])
        | ("share" | "revoke", [_, _])
        | ("grant", [_, _, _]) => {
            let msg = std::iter::once(op)
                .chain(rest[1..].iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            println!("{}", admin(&rest[0], &msg).await?);
            Ok(())
        }
        _ => bail!("invalid {op} arguments, see retern --help"),
    }
}
