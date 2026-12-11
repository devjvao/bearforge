use std::{
    env,
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    process::{self, Command},
    thread,
    time::{Duration, Instant},
};

fn main() {
    let root = PathBuf::from(env::var_os("BEARFORGE_STATUS_PROBE_ROOT").unwrap());
    let mut started = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("git-started"))
        .unwrap();
    started.write_all(b"started\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("git-release").is_file() {
        assert!(
            Instant::now() < deadline,
            "the status test did not release Git"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let status = Command::new(env::var_os("BEARFORGE_STATUS_PROBE_GIT").unwrap())
        .args(env::args_os().skip(1))
        .status()
        .unwrap();
    process::exit(status.code().unwrap_or(1));
}
