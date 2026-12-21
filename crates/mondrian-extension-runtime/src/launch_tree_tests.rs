use super::*;

#[test]
fn worker_retires_descendants_on_cancel_drop_and_leader_exit() {
    use std::io::{BufRead, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const ROLE: &str = "MONDRIAN_TEST_JOB_ROLE";
    let executable = std::env::current_exe().unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    let args = ["--exact", &name, "--nocapture"];
    match std::env::var(ROLE).as_deref() {
        Ok("helper") => {
            writeln!(std::io::stdout().lock(), "\nhelper={}", std::process::id()).unwrap();
            std::io::stdout().flush().unwrap();
            // Also expire on our own if the lifetime contract regresses.
            std::thread::sleep(Duration::from_secs(20));
            return;
        }
        Ok("leader") => {
            let helper = Command::new(&executable)
                .args(args)
                .env(ROLE, "helper")
                .stdin(Stdio::null())
                .stdout(Stdio::inherit())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            // Intentionally leave the helper alive and holding stdout.
            drop(helper);
            let _ = std::io::stdin().read(&mut [0]);
            return;
        }
        _ => {}
    }
    for mode in ["cancel", "drop", "exit"] {
        let Worker { mut process, input, output } = Launch {
            program: &executable,
            args: args.map(OsString::from).into(),
            profile: None,
            env: vec![(ROLE, "leader".into())],
            #[cfg(target_os = "linux")]
            browser_networkless: false,
        }
        .start()
        .unwrap();
        // Keep stdout open for the test harness's final result on normal exit.
        let mut reader = io::BufReader::new(output);
        let pid = reader
            .by_ref()
            .lines()
            .find_map(|line| line.unwrap().strip_prefix("helper=")?.parse::<u32>().ok())
            .unwrap();
        #[cfg(windows)]
        let check_exit = process.observe_helper(pid);
        #[cfg(unix)]
        process.assert_helper_group(pid);
        let start = std::time::Instant::now();
        match mode {
            "cancel" => {
                process.kill().unwrap();
                assert!(!process.status(true).unwrap().unwrap().success());
            }
            "drop" => drop(process),
            _ => {
                drop(input);
                assert!(process.status(true).unwrap().unwrap().success());
            }
        }
        #[cfg(windows)]
        check_exit();
        // A helper retaining stdout would keep the real supervisor's pipe
        // reader blocked until the helper's own 20-second deadline.
        reader.read_to_end(&mut Vec::new()).unwrap();
        assert!(start.elapsed() < Duration::from_secs(10), "{mode}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn browser_network_policy_survives_exec_and_preserves_local_ipc() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    const ROLE: &str = "MONDRIAN_TEST_WEB_NETWORK";
    let executable = std::env::current_exe().unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    let args = ["--exact", &name, "--nocapture"];
    if let Ok(role) = std::env::var(ROLE) {
        for (family, kind, protocol, allowed) in [
            (libc::AF_INET, libc::SOCK_STREAM, 0, false),
            (libc::AF_INET6, libc::SOCK_DGRAM, 0, false),
            (libc::AF_UNIX, libc::SOCK_STREAM, 0, true),
            (libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_ROUTE, true),
            (
                libc::AF_NETLINK,
                libc::SOCK_RAW,
                libc::NETLINK_USERSOCK,
                false,
            ),
        ] {
            // SAFETY: each successful socket is immediately closed; no address
            // or connection is created by this policy check.
            let fd = unsafe { libc::socket(family, kind, protocol) };
            if allowed {
                assert!(
                    fd >= 0,
                    "{family}/{protocol}: {}",
                    io::Error::last_os_error()
                );
                unsafe {
                    libc::close(fd);
                }
            } else {
                assert_eq!(fd, -1);
                assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
            }
        }
        if role == "leader" {
            let status = Command::new(&executable)
                .args(args)
                .env(ROLE, "child")
                .stdin(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }
        return;
    }
    let Worker { mut process, input, mut output } = Launch {
        program: &executable,
        args: args.map(OsString::from).into(),
        profile: None,
        env: vec![(ROLE, "leader".into())],
        browser_networkless: true,
    }
    .start()
    .unwrap();
    drop(input);
    let mut log = String::new();
    output.read_to_string(&mut log).unwrap();
    assert!(process.status(true).unwrap().unwrap().success(), "{log}");
}

#[cfg(target_os = "macos")]
#[test]
fn browser_network_profile_denies_local_tcp_and_udp() {
    use std::{
        io::Read,
        net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    };
    const ROLE: &str = "MONDRIAN_TEST_WEB_NETWORK_PORT";
    let executable = std::env::current_exe().unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    if let Ok(ports) = std::env::var(ROLE) {
        let (tcp, udp) = ports.split_once(',').unwrap();
        let tcp: u16 = tcp.parse().unwrap();
        let udp_port: u16 = udp.parse().unwrap();
        let error = TcpStream::connect((Ipv4Addr::LOCALHOST, tcp)).unwrap_err();
        assert!(matches!(
            error.raw_os_error(),
            Some(libc::EPERM) | Some(libc::EACCES)
        ));
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));
        match udp {
            Ok(socket) => {
                let error = socket.send_to(b"probe", (Ipv4Addr::LOCALHOST, udp_port)).unwrap_err();
                assert!(matches!(
                    error.raw_os_error(),
                    Some(libc::EPERM) | Some(libc::EACCES)
                ));
            }
            Err(error) => assert!(matches!(
                error.raw_os_error(),
                Some(libc::EPERM) | Some(libc::EACCES)
            )),
        }
        return;
    }
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    tcp.set_nonblocking(true).unwrap();
    udp.set_nonblocking(true).unwrap();
    let tcp_port = tcp.local_addr().unwrap().port();
    let udp_port = udp.local_addr().unwrap().port();
    let Worker { mut process, input, mut output } = Launch {
        program: Path::new("/usr/bin/sandbox-exec"),
        args: vec![
            "-p".into(),
            BROWSER_NETWORK_PROFILE.into(),
            executable.into_os_string(),
            "--exact".into(),
            name.into(),
            "--nocapture".into(),
        ],
        profile: None,
        env: vec![(ROLE, format!("{tcp_port},{udp_port}").into())],
    }
    .start()
    .unwrap();
    drop(input);
    let mut log = String::new();
    output.read_to_string(&mut log).unwrap();
    assert!(process.status(true).unwrap().unwrap().success(), "{log}");
    assert_eq!(tcp.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(
        udp.recv_from(&mut [0; 32]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}
