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
