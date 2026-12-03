//! `symfony new` on the real skeleton: the project is generated once by the
//! binary under this crate's `CARGO_TARGET_TMPDIR`, then built, linted,
//! served and tested with Cargo, every run sharing one target dir.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// One Cargo run at a time on the shared target dir.
static CARGO: Mutex<()> = Mutex::new(());

fn tmp() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("symfony-new")
}

fn target_dir() -> PathBuf {
    tmp().join("target")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn assert_success(output: &Output, what: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{what} must succeed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// `symfony new <tmp>/mon-api --rust`, run once per test binary.
fn project() -> &'static Path {
    static PROJECT: OnceLock<PathBuf> = OnceLock::new();
    PROJECT.get_or_init(|| {
        let project = tmp().join("mon-api");
        // A project left by an earlier run of this test.
        if project.exists() {
            fs::remove_dir_all(&project).expect("remove the previous project");
        }
        fs::create_dir_all(tmp()).expect("create the temp dir");
        let output = Command::new(env!("CARGO_BIN_EXE_symfony"))
            .arg("new")
            .arg(&project)
            .arg("--rust")
            .output()
            .expect("run symfony new");
        assert_success(&output, "symfony new");
        project
    })
}

/// Runs Cargo on the generated project; target and build dirs are set on
/// the command line, which wins over the environment. `rest` goes after
/// `--`.
fn cargo(args: &[&str], rest: &[&str]) -> Output {
    let project = project();
    let _lock = CARGO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target_dir = target_dir();
    let mut command = Command::new(std::env::var("CARGO").expect("cargo test sets CARGO"));
    command
        .arg("--config")
        .arg(format!(
            "build.build-dir={:?}",
            target_dir.display().to_string()
        ))
        .args(args)
        .args(["--quiet", "--color", "never", "--manifest-path"])
        .arg(project.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir);
    if !rest.is_empty() {
        command.arg("--").args(rest);
    }
    command
        .output()
        .expect("run cargo on the generated project")
}

/// Criterion 1 except its last part: the skills of `.agents/skills/` come
/// with US-12.1 (DEV-SFR-68), so this test does not check them.
#[test]
fn skeleton_follows_the_symfony_layout() {
    let project = project();
    for path in [
        "bin/console.rs",
        "config/packages/framework.rs",
        "config/routes.rs",
        "config/services.rs",
        "migrations",
        "src/kernel.rs",
        "src/controller",
        "src/entity",
        "src/repository",
        "src/command",
        "src/message",
        "src/message_handler",
        "src/event_subscriber",
        "src/security",
        "tests",
        "AGENTS.md",
    ] {
        assert!(project.join(path).exists(), "no {path} in the project");
    }
    let lib = read(&project.join("src/lib.rs"));
    for module in ["routes", "services", "framework", "monolog"] {
        assert!(
            lib.contains(&format!("pub mod {module};")),
            "src/lib.rs does not include config's {module}:\n{lib}"
        );
    }
    let manifest = read(&project.join("Cargo.toml"));
    assert_eq!(manifest.matches("[[bin]]").count(), 1, "{manifest}");
    assert!(
        manifest.contains("[[bin]]\nname = \"console\"\npath = \"bin/console.rs\""),
        "{manifest}"
    );
    assert!(!project.join("src/main.rs").exists() && !project.join("src/bin").exists());
    // The application alone: the framework and the repository's own files
    // stay in the repository.
    for repository_only in ["framework", "scripts", "CLAUDE.md"] {
        assert!(
            !project.join(repository_only).exists(),
            "{repository_only} was copied"
        );
    }
    assert_eq!(
        read(&project.join("AGENTS.md")),
        symfony_installer::PROJECT_AGENTS
    );
    let gitignore = read(&project.join(".gitignore"));
    assert!(
        gitignore.lines().any(|line| line == ".env.local"),
        "{gitignore}"
    );
}

/// The text of `manifest` from `[profile.dev]` to `[workspace]`.
fn profile_dev(manifest: &str) -> &str {
    let start = manifest.find("[profile.dev]").expect("a [profile.dev]");
    let end = manifest.find("\n[workspace]\n").expect("a [workspace]");
    &manifest[start..end]
}

#[test]
fn skeleton_depends_on_symfony_alone_and_copies_profile_dev() {
    let manifest = read(&project().join("Cargo.toml"));
    for section in ["[dependencies]", "[build-dependencies]"] {
        let start = manifest.find(section).expect(section) + section.len();
        let dependencies: Vec<&str> = manifest[start..]
            .lines()
            .take_while(|line| !line.starts_with('['))
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        assert_eq!(dependencies.len(), 1, "{section}: {dependencies:?}");
        assert!(
            dependencies[0].starts_with("symfony = "),
            "{dependencies:?}"
        );
    }
    let workspace = read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml"));
    assert_eq!(profile_dev(&manifest), profile_dev(&workspace));
}

#[test]
fn generated_project_is_named_and_builds_with_clippy_clean() {
    let manifest = read(&project().join("Cargo.toml"));
    assert!(manifest.contains("name = \"mon-api\""), "{manifest}");
    // `APP_DEBUG` follows `APP_ENV`, so `prod` alone turns debug off.
    assert_eq!(read(&project().join(".env")), "APP_ENV=dev\n");
    assert!(!manifest.contains("name = \"skeleton\""), "{manifest}");
    // A workspace of its own, without the framework's members.
    assert!(manifest.ends_with("\n[workspace]\n"), "{manifest}");
    assert!(
        !manifest.contains("members") && !manifest.contains("[workspace."),
        "{manifest}"
    );
    assert_success(&cargo(&["build"], &[]), "cargo build");
    assert_success(
        &cargo(&["clippy", "--all-targets"], &["-D", "warnings"]),
        "cargo clippy",
    );
}

#[test]
fn new_refuses_an_existing_directory() {
    let existing = tmp().join("existing");
    fs::create_dir_all(&existing).expect("create the directory");
    fs::write(existing.join("keep.txt"), "mine").expect("write a file");
    let output = Command::new(env!("CARGO_BIN_EXE_symfony"))
        .arg("new")
        .arg(&existing)
        .output()
        .expect("run symfony new");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("already exists"), "{stderr}");
    assert_eq!(read(&existing.join("keep.txt")), "mine");
}

/// A project generated under `dir`, used as a skeleton, with local files a
/// developer left.
fn skeleton_with_local_files(dir: &Path) -> PathBuf {
    let skeleton = dir.join("skeleton");
    if dir.exists() {
        fs::remove_dir_all(dir).expect("remove the previous copy");
    }
    fs::create_dir_all(dir).expect("create the temp dir");
    symfony_installer::new_project(&skeleton).expect("copy the skeleton");
    for local in [".env", ".env.local", ".env.dev.local", "config/.env.local"] {
        fs::write(skeleton.join(local), "DATABASE_PASSWORD=hunter2\n").expect("write a local file");
    }
    for local in ["target", "var"] {
        fs::create_dir(skeleton.join(local)).expect("create a local directory");
        fs::write(skeleton.join(local).join("junk"), "").expect("write a local file");
    }
    skeleton
}

#[test]
fn new_does_not_copy_local_files() {
    let dir = tmp().join("local-files");
    let skeleton = skeleton_with_local_files(&dir);
    let project = dir.join("copy");
    symfony_installer::new_project_from(&skeleton, &project).expect("generate");
    for local in [
        ".env.local",
        ".env.dev.local",
        "config/.env.local",
        "target",
        "var",
    ] {
        assert!(!project.join(local).exists(), "{local} was copied");
    }
    // Written, not copied.
    assert_eq!(read(&project.join(".env")), "APP_ENV=dev\n");
}

/// A checkout with CRLF line endings (Git's `core.autocrlf` on Windows):
/// the framework's workspace tables must go all the same, or the project
/// lists members it does not have and Cargo refuses its manifest.
#[test]
fn new_drops_the_workspace_tables_of_a_crlf_manifest() {
    let dir = tmp().join("crlf");
    let skeleton = skeleton_with_local_files(&dir);
    let root = read(&Path::new(symfony_installer::SKELETON_DIR).join("Cargo.toml"));
    // LF first: the root manifest is already CRLF in such a checkout.
    let crlf = root.replace("\r\n", "\n").replace('\n', "\r\n");
    fs::write(skeleton.join("Cargo.toml"), crlf).expect("write a CRLF manifest");
    let project = dir.join("crlf-api");
    symfony_installer::new_project_from(&skeleton, &project).expect("generate");
    let manifest = read(&project.join("Cargo.toml"));
    assert!(manifest.ends_with("\r\n[workspace]\r\n"), "{manifest}");
    assert!(
        !manifest.contains("members") && !manifest.contains("[workspace."),
        "{manifest}"
    );
}

/// Sixteen runs race on one path, fifty times: the check and the creation
/// of the directory must be one step, or a loser removes the winner's
/// project (it did in every run before the fix).
#[test]
fn concurrent_new_on_one_path_keeps_the_winner() {
    let dir = tmp().join("concurrent");
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("remove the previous run");
    }
    fs::create_dir_all(&dir).expect("create the temp dir");
    for round in 0..50 {
        let project = dir.join(format!("race{round}"));
        let results: Vec<_> = std::thread::scope(|scope| {
            let runs: Vec<_> = (0..16)
                .map(|_| {
                    let project = &project;
                    scope.spawn(|| symfony_installer::new_project(project))
                })
                .collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        for result in &results {
            if let Err(error) = result {
                assert!(
                    matches!(error, symfony_installer::InstallError::Exists(_)),
                    "{error}"
                );
            }
        }
        // The losers left the winner's project whole.
        assert!(read(&project.join("Cargo.toml")).contains(&format!("name = \"race{round}\"")));
        assert!(project.join("src/lib.rs").exists());
    }
}

/// Kills the console when the test ends, passed or failed.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_get(addr: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect to the console");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set the timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .expect("send the request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the response");
    response
}

#[test]
fn console_serve_answers_health() {
    assert_success(&cargo(&["build"], &[]), "cargo build");
    let mut server = Server(
        Command::new(target_dir().join("debug/console"))
            .args(["serve", "--listen", "127.0.0.1:0"])
            .current_dir(project())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start bin/console serve"),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().expect("piped stdout"))
        .read_line(&mut line)
        .expect("read the first line");
    let addr: SocketAddr = line
        .trim_end()
        .strip_prefix("Listening on http://")
        .unwrap_or_else(|| panic!("unexpected first line {line:?}"))
        .parse()
        .expect("an address");
    let response = http_get(addr, "/health");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with(r#"{"status":"ok"}"#), "{response}");
}

#[test]
fn skeleton_test_covers_the_autowired_service() {
    let stdout = assert_success(
        &cargo(
            &["test", "--test", "app"],
            &["--exact", "home_greets_through_the_autowired_greeter"],
        ),
        "the skeleton's test",
    );
    assert!(stdout.contains("1 passed"), "{stdout}");
}
