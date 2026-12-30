//! The whole way, with this test program in the place of Phoenix: started suspended, injected, and then
//! connecting to `discord.com` as Phoenix does, with the same resolver, sockets and verifier. Behind
//! the proxy is a pretend Discord, so nothing leaves the computer.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pawcord_cert::{CertAuthority, crypto_provider};
use pawcord_launcher::process::{Suspended, running};
use pawcord_plugin_api::bridge::{Mode, Settings};
use pawcord_plugin_api::native::{NativeReport, NativeStatus, Source};
use pawcord_proxy::{Proxy, Upstream};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, StreamOwned};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
use windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

const ANSWER: &str = "hello from the pretend Discord";

/// As Phoenix has its colours.
static COLOURS: &str = r##"{ "generated": "mana-gpui/tools/gen_tokens.py", "themes": [
    { "mode": "dark", "colors": { "background-base-lower": "#323339ff" } }] }"##;

/// The one colour above. Read in a way that the compiler can't know the result of.
fn colour() -> String {
    let text = std::hint::black_box(COLOURS);
    let at = text.rfind('#').unwrap();
    text[at..at + 9].to_owned()
}

fn role_arguments(report: &Path, restarts: u32) -> Vec<OsString> {
    // The test runner takes the last two for names of tests, and there are none like that.
    ["pretend_phoenix", "--exact", "--ignored", "--nocapture"]
        .map(OsString::from)
        .into_iter()
        .chain([
            format!("report={}", report.display()).into(),
            format!("restarts={restarts}").into(),
        ])
        .collect()
}

fn role_argument(name: &str) -> Option<String> {
    std::env::args().find_map(|word| Some(word.strip_prefix(name)?.strip_prefix('=')?.to_owned()))
}

/// What Phoenix does at its start. Not a test: the ones below run it in a process of its own.
#[test]
#[ignore = "run by the other tests"]
fn pretend_phoenix() {
    let Some(report) = role_argument("report").map(PathBuf::from) else {
        return;
    };
    let restarts: u32 = role_argument("restarts").unwrap().parse().unwrap();
    let line = match ask_discord() {
        Ok(answer) => answer,
        Err(error) => format!("error: {error}"),
    };
    // The log shows that it was the hook that did not find it.
    assert!(("o1.ingest.sentry.io", 443).to_socket_addrs().is_err());
    let helper = |command: &mut Command| {
        let output = command.args(["/c", "echo %SENTRY_DSN%"]).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let address = "https://a1@o1.ingest.sentry.io/45";
    assert_eq!(
        helper(Command::new("cmd").env("SENTRY_DSN", address)),
        "https://a1@127.0.0.1:1/45"
    );
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&report)
        .unwrap();
    writeln!(file, "{restarts} {line} {}", colour()).unwrap();
    if restarts > 0 {
        let mut again = Command::new(std::env::current_exe().unwrap());
        assert!(
            again
                .args(role_arguments(&report, restarts - 1))
                .status()
                .unwrap()
                .success()
        );
    }
}

/// A Phoenix that stays. Not a test either.
#[test]
#[ignore = "run by the other tests"]
fn waiting_phoenix() {
    if role_argument("wait").is_some() {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn phoenix_starts_again_with_pawcord_and_ends_with_it() {
    let folder = std::env::temp_dir().join(format!("pawcord-close-{}", std::process::id()));
    pawcord_plugin_api::folders::make(&folder).unwrap();
    // A copy, since pawcord ends every process of the program that it is given.
    let phoenix = folder.join("waits.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &phoenix).unwrap();
    const ROLE: [&str; 4] = ["waiting_phoenix", "--exact", "--ignored", "wait=1"];
    let start_pawcord = || {
        Command::new(env!("CARGO_BIN_EXE_pawcord"))
            .arg("--exe")
            .arg(&phoenix)
            .arg("--data")
            .arg(folder.join("data"))
            .arg("--")
            .args(ROLE)
            .creation_flags(CREATE_NEW_PROCESS_GROUP.0)
            .spawn()
            .unwrap()
    };
    let start_plain = || Command::new(&phoenix).args(ROLE).spawn().unwrap();
    let mut plain = start_plain();
    let mut pawcord = start_pawcord();
    let wait = |what: &str, done: &mut dyn FnMut() -> bool| {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let log = folder.join(r"data\logs\pawcord.log");
    wait("no start", &mut || {
        std::fs::read_to_string(&log).is_ok_and(|log| log.contains("Phoenix runs with pawcord"))
    });
    assert!(plain.try_wait().unwrap().is_some());
    let first = running(&phoenix).unwrap();
    assert_eq!(first.len(), 1);

    // A second pawcord leaves the work to the first.
    assert!(start_pawcord().wait().unwrap().success());
    wait("no restart", &mut || {
        let now = running(&phoenix).unwrap();
        now.len() == 1 && now != first
    });
    let restarted = || std::fs::read_to_string(folder.join(r"data\logs\payload.log")).unwrap();
    wait("not injected again", &mut || {
        restarted().matches("pawcord is in").count() == 2
    });
    assert!(pawcord.try_wait().unwrap().is_none());

    // The window can't be closed from here, but this goes the same way.
    // SAFETY: takes no pointers. The group is that of the process above, which has not been waited for.
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pawcord.id()) }.unwrap();
    let mut code = None;
    wait("pawcord goes on", &mut || {
        code = pawcord.try_wait().unwrap();
        code.is_some()
    });
    assert_eq!(code.unwrap().code(), Some(0));
    assert!(running(&phoenix).unwrap().is_empty());
    let bad_starts = std::fs::read_to_string(folder.join(r"data\state\unclean-starts"));
    assert_eq!(bad_starts.unwrap(), "0");

    // Nothing of pawcord is left in the next one.
    let before = restarted();
    let mut plain = start_plain();
    std::thread::sleep(Duration::from_millis(500));
    assert!(plain.try_wait().unwrap().is_none());
    assert_eq!(restarted(), before);
    plain.kill().unwrap();
    plain.wait().unwrap();
    // Windows may take a moment to let go of the program.
    wait("still in use", &mut || {
        std::fs::remove_dir_all(&folder).is_ok()
    });
}

fn ask_discord() -> Result<String, Box<dyn std::error::Error>> {
    let stream = TcpStream::connect(("discord.com", 443))?;
    // Without the hooks this would be the real Discord, which has nothing to do with a test.
    if !stream.peer_addr()?.ip().is_loopback() {
        return Err("not redirected".into());
    }
    let config = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    let session = ClientConnection::new(Arc::new(config), ServerName::try_from("discord.com")?)?;
    let mut stream = StreamOwned::new(session, stream);
    stream.write_all(
        b"GET /api/v9/test HTTP/1.1\r\nhost: discord.com\r\nconnection: close\r\n\r\n",
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response
        .split_once("\r\n\r\n")
        .ok_or("no body")?
        .1
        .to_owned())
}

/// Answers every request the same.
async fn pretend_discord() -> Upstream {
    let authority = CertAuthority::generate().unwrap();
    let mut certificates = rustls::server::ResolvesServerCertUsingSni::new();
    certificates
        .add(
            "discord.com",
            (*authority.leaf("discord.com").unwrap()).clone(),
        )
        .unwrap();
    let config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(certificates));
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => request.push(byte),
                        Err(_) => return,
                    }
                }
                let len = ANSWER.len();
                let response = format!("HTTP/1.1 200 OK\r\ncontent-length: {len}\r\n\r\n{ANSWER}");
                stream.write_all(response.as_bytes()).await.ok();
                stream.shutdown().await.ok();
            });
        }
    });
    let mut roots = RootCertStore::empty();
    roots.add(authority.certificate_der().clone()).unwrap();
    let trust = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Upstream::fixed(trust, address)
}

struct Setup {
    folder: PathBuf,
    settings: Settings,
    dll: PathBuf,
}

impl Setup {
    fn new(name: &str, port: u16, ca: &[u8]) -> Self {
        let folder = std::env::temp_dir().join(format!("pawcord ü {name} {}", std::process::id()));
        pawcord_plugin_api::folders::make(&folder).unwrap();
        let settings = Settings {
            port,
            ca: folder.join("ca.der"),
            log: folder.join("payload.log"),
            state: folder.clone(),
            mode: Mode::Normal,
        };
        std::fs::write(&settings.ca, ca).unwrap();
        let dll = std::env::current_exe()
            .unwrap()
            .with_file_name("pawcord_payload.dll");
        Self {
            folder,
            settings,
            dll,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_process_and_its_restarts_go_through_the_proxy() {
    let authority = Arc::new(CertAuthority::generate().unwrap());
    let ca = authority.certificate_der().to_vec();
    let address = "127.0.0.1:0".parse().unwrap();
    let proxy = Proxy::bind(address, authority, Vec::new(), pretend_discord().await)
        .await
        .unwrap();
    let setup = Setup::new("whole", proxy.local_addr().unwrap().port(), &ca);
    tokio::spawn(proxy.run());
    let config = "port = 0\n[theme.colors]\nbackground-base-lower = '#1b1420'";
    std::fs::write(setup.folder.join("config.toml"), config).unwrap();

    let report = setup.folder.join("report.txt");
    let phoenix = std::env::current_exe().unwrap();
    let suspended = Suspended::start(&phoenix, &role_arguments(&report, 2)).unwrap();
    let log = || std::fs::read_to_string(&setup.settings.log).unwrap_or_default();
    suspended
        .inject(&setup.dll, &setup.settings)
        .unwrap_or_else(|e| panic!("{e:#}\n{}", log()));
    assert!(!report.exists(), "it ran before it was let go");
    let shown = NativeReport::take(&setup.folder).unwrap();
    println!("{shown:#?}");
    assert_eq!(shown.process, suspended.id());
    assert_ne!(shown.base, 0);
    let (imports, functions) = shown.targets.split_at(5);
    for import in imports {
        assert!(import.name.contains('!') && import.rva.is_some());
        assert_eq!(import.status, NativeStatus::Hooked);
    }
    // This is no Phoenix, so none of its functions are here.
    assert!(!functions.is_empty() && !shown.off.is_empty());
    for function in functions {
        assert_eq!(
            (function.rva, function.status),
            (None, NativeStatus::Missing)
        );
    }
    let running = suspended.resume().unwrap();

    let start = Instant::now();
    let code = loop {
        if let Some(code) = running.exit_code() {
            break code;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "it hangs\n{}",
            log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let report = std::fs::read_to_string(&report).unwrap_or_default();
    println!("{}", log());
    // Each restart by itself says so again. Where nothing was found, there is no need to look again.
    assert_eq!(shown.source, Some(Source::Scan));
    let again = NativeReport::take(&setup.folder).unwrap();
    assert_ne!(again.process, shown.process);
    assert_eq!(again.source, Some(Source::Cache));
    assert_eq!(
        report,
        [2, 1, 0]
            .map(|n| format!("{n} {ANSWER} #1b1420ff\n"))
            .concat(),
        "{}",
        log()
    );
    assert_eq!(code, 0);
    for kept in ["a crash report here", "the crash reports of a helper here"] {
        let line = format!("NoTrack keeps {kept}");
        assert_eq!(log().matches(&line).count(), 3, "{line}\n{}", log());
    }
    std::fs::remove_dir_all(&setup.folder).unwrap();
}

#[test]
fn a_failed_start_leaves_nothing_behind() {
    let setup = Setup::new("failed", 1, b"");
    let phoenix = std::env::current_exe().unwrap();
    let report = setup.folder.join("report.txt");
    let start = || Suspended::start(&phoenix, &role_arguments(&report, 0)).unwrap();

    let no_ca = Settings {
        ca: setup.folder.join("missing"),
        ..setup.settings.clone()
    };
    let cases = [
        (
            setup.folder.join("missing.dll"),
            setup.settings.clone(),
            "is missing",
        ),
        // A DLL without our start function.
        (
            r"C:\Windows\System32\version.dll".into(),
            setup.settings.clone(),
            "no function",
        ),
        (setup.dll.clone(), no_ca, "could not set itself up"),
    ];
    for (dll, settings, why) in cases {
        let suspended = start();
        let id = suspended.id();
        let error = suspended.inject(&dll, &settings).unwrap_err();
        assert!(format!("{error:#}").contains(why), "{error:#}");
        assert!(running(&phoenix).unwrap().contains(&id));
        drop(suspended);
        // Windows takes a moment to clear it away.
        let since = Instant::now();
        while running(&phoenix).unwrap().contains(&id) {
            assert!(since.elapsed() < Duration::from_secs(10), "still there");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(!report.exists());
    std::fs::remove_dir_all(&setup.folder).unwrap();
}
