//! Prepare an application-owned Python environment using uv, shared by both clients.
//!
//! Setup never starts models. Environments are keyed by the bundled source revision:
//! an upgrade cannot replace packages underneath a running inference process.
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use fs2::FileExt;
use std::{
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

const ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.tar.gz"));
const REVISION: &str = env!("ACEMUSIC_RUNTIME_REVISION");
// Setup installs with `uv sync --frozen`. A uv older than the one that wrote uv.lock reads
// its format revision as stale and stops every installation: uv 0.12.22 and later write
// revision 5, which uv.lock has. CI checks uv.lock with this version (desktop.yml, `lock`).
const UV_VERSION: &str = "0.13.12";

/// Installation location shared by the GUI and terminal, independent of cwd/Conda.
pub fn root() -> PathBuf {
    if let Some(path) = env::var_os("ACEMUSIC_RUNTIME_DIR") {
        return std::path::absolute(&path).unwrap_or_else(|_| PathBuf::from(path));
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let data = if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"))
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
    };
    data.join("acemusic/runtime")
}

fn environment(root: &Path) -> PathBuf {
    root.join(REVISION).join("venv")
}

/// The interpreter of a virtual environment or a conda environment.
///
/// A venv keeps its interpreter in `bin/` or `Scripts/`. Conda puts the base interpreter at
/// the root of the environment on Windows and in `bin/` elsewhere; it does not use
/// `Scripts/python.exe` for the one it activates, so the layout has to be probed rather
/// than assumed.
pub fn environment_python(environment: &Path) -> Option<PathBuf> {
    let candidates = if cfg!(windows) {
        ["Scripts/python.exe", "python.exe"]
    } else {
        ["bin/python", "python"]
    };
    candidates
        .iter()
        .map(|relative| environment.join(relative))
        .find(|python| python.is_file())
}

pub(crate) fn interpreter(environment: &Path) -> PathBuf {
    environment.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    })
}

fn ready_at(root: &Path) -> Option<PathBuf> {
    let revision = root.join(REVISION);
    let (python, marker) = if let Ok(name) = fs::read_to_string(revision.join("active")) {
        let directory = revision.join(uuid::Uuid::parse_str(&name).ok()?.to_string());
        (
            interpreter(&directory.join("venv")),
            directory.join("ready"),
        )
    } else {
        (interpreter(&environment(root)), revision.join("ready"))
    };
    (python.is_file() && fs::read_to_string(marker).ok().as_deref() == Some(REVISION))
        .then_some(python)
}

pub fn ready_python() -> Option<PathBuf> {
    ready_at(&root())
}

/// The source checkout containing `cwd`, if any.
///
/// A folder that merely contains an `acemusic` directory is not a checkout: the
/// installed program creates data folders of that name, and treating one as a
/// checkout let an unrelated activated environment (a conda base, say) stand in
/// for the managed runtime. The engine module and the project file together are
/// what a real checkout has.
fn checkout_root_from(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|p| p.join("acemusic/engine.py").is_file() && p.join("pyproject.toml").is_file())
        .map(Path::to_path_buf)
}

fn checkout_root() -> Option<PathBuf> {
    checkout_root_from(&env::current_dir().ok()?)
}

/// The environment kept beside the checkout. A checkout runs its own code, so its
/// own environment comes before a managed runtime that holds an installed
/// snapshot of that code.
fn checkout_venv_python() -> Option<PathBuf> {
    environment_python(&checkout_root()?.join(".venv"))
}

/// The interpreter the user activated in a shell inside the checkout.
///
/// Installers disagree on the variable they set (`VIRTUAL_ENV` for venv and uv,
/// `CONDA_PREFIX` for conda, which sets neither of the others), so all of them
/// are read. Without this a conda session looked like "no environment at all"
/// and every command started a full uv download. But an activated environment is
/// only a guess about intent - a conda base has no `acemusic` package - so it
/// ranks below a ready managed runtime; `ACEMUSIC_PYTHON` remains the explicit
/// way to choose a developer environment over the managed one.
fn activated_checkout_python() -> Option<PathBuf> {
    checkout_root()?;
    for variable in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(prefix) = env::var_os(variable)
            && let Some(python) = environment_python(Path::new(&prefix))
        {
            return Some(python);
        }
    }
    None
}

fn choose_python(
    checkout_venv: Option<PathBuf>,
    ready: Option<PathBuf>,
    activated: Option<PathBuf>,
) -> Option<PathBuf> {
    checkout_venv.or(ready).or(activated)
}

/// The interpreter a launch should use when `ACEMUSIC_PYTHON` does not name one:
/// the checkout's own environment, then the ready managed runtime, then an
/// environment activated inside the checkout.
pub fn preferred_python() -> Option<PathBuf> {
    choose_python(
        checkout_venv_python(),
        ready_python(),
        activated_checkout_python(),
    )
}

/// A profile selects packages, never weights. XL, Turbo and SFT use the
/// same environment. Only the optional vLLM backend changes the package set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Same installation as Flash on Apple silicon, with explicit package checks.
    Mlx,
    Flash,
    Yue2,
    Step10,
    Step15,
    Step15Vllm,
}

/// Resolve directory aliases, but preserve the venv identity at the last symlink.
pub fn same_interpreter(a: &Path, b: &Path) -> bool {
    fn identity(path: &Path) -> Option<PathBuf> {
        Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
    }
    a == b || identity(a).zip(identity(b)).is_some_and(|(a, b)| a == b)
}

fn external_python() -> Option<PathBuf> {
    env::var_os("ACEMUSIC_PYTHON")
        .map(PathBuf::from)
        .or_else(checkout_venv_python)
}

/// A wheel-installed CLI may have an interpreter beside it, but a native
/// archive in ~/.local/bin may also sit next to an unrelated Python.
/// Probe only this implicit candidate; explicit developer interpreters retain
/// their existing semantics.
fn wheel_python_at(executable: &Path) -> Option<PathBuf> {
    let python = environment_python(executable.parent()?)?;
    let mut check = Command::new(&python);
    isolate(&mut check);
    quiet_console(&mut check);
    // Do not import the engine or initialize an accelerator to discover a wheel.
    let code = "from importlib.util import find_spec\n\
                from importlib.metadata import version\n\
                import sys\n\
                sys.exit(0 if find_spec('acemusic.engine') is not None and \
                version('acemusic') == sys.argv[1] else 1)";
    check
        .args(["-I", "-c", code, env!("CARGO_PKG_VERSION")])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|_| python)
}

fn wheel_python() -> Option<PathBuf> {
    let exe = fs::canonicalize(env::current_exe().ok()?).ok()?;
    wheel_python_at(&exe)
}

impl Profile {
    /// Flash and all optional generators use one native environment on Apple silicon.
    pub fn shared_mlx() -> bool {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return false;
        }
        // The service can create or repair a managed installation. For an
        // existing external interpreter, probe the same one a launch would use.
        let profile = Self::Mlx;
        profile.python().is_none_or(|python| {
            profile.managed().as_ref() == Some(&python) || profile.has_packages(&python)
        })
    }

    pub fn preferred(self) -> Self {
        if matches!(self, Self::Yue2 | Self::Step10 | Self::Step15) && Self::shared_mlx() {
            return Self::Mlx;
        }
        self
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mlx => "mlx",
            Self::Flash => "flash",
            Self::Yue2 => "yue2",
            Self::Step10 => "step10",
            Self::Step15 => "step15",
            Self::Step15Vllm => "step15-vllm",
        }
    }

    fn base(self, root: &Path) -> PathBuf {
        // Preserve existing Flash installations and the shared Python and uv cache.
        if matches!(self, Self::Flash | Self::Mlx) {
            return root.to_owned();
        }
        static PLATFORM: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            let os = env::consts::OS;
            let arch = env::consts::ARCH;
            let rocm = os == "linux"
                && rocm_setup(os, crate::hardware::detect().gpu().map(|gpu| gpu.vendor));
            let build = if rocm {
                "rocm"
            } else if os == "macos" {
                "metal"
            } else {
                "cuda"
            };
            let version = if rocm { ROCM_PYTHON } else { MANAGED_PYTHON };
            format!("{os}-{arch}-{build}-py{version}")
        });
        root.join("profiles")
            .join(PLATFORM.as_str())
            .join(self.name())
    }

    fn managed(self) -> Option<PathBuf> {
        self.managed_at(&root())
    }

    fn managed_at(self, root: &Path) -> Option<PathBuf> {
        let own = ready_at(&self.base(root));
        if self == Self::Step15 && own.is_none() {
            // The vLLM profile also installs the full step15 extra. Reuse its
            // interpreter for Transformers without changing the LM backend.
            // Keep installs and repairs in the requested profile's own directory.
            return ready_at(&Self::Step15Vllm.base(root));
        }
        own
    }

    /// Only consider an explicitly selected interpreter or a verified installation.
    /// An arbitrary python on PATH must not make an optional model appear ready.
    pub fn python(self) -> Option<PathBuf> {
        choose_python(
            external_python(),
            self.managed(),
            activated_checkout_python(),
        )
        .or_else(|| wheel_python().filter(|python| self.has_packages(python)))
    }

    pub fn available(self) -> bool {
        self.python()
            .is_some_and(|python| self.has_packages(&python))
    }

    fn extras(self) -> &'static [&'static str] {
        match self {
            Self::Mlx => &["mlx"],
            Self::Yue2 => &["yue2"],
            Self::Step10 => &["step15", "step10"],
            Self::Step15 => &["step15"],
            Self::Step15Vllm => &["step15", "vllm"],
            // Flash uses the platform defaults resolved during installation.
            Self::Flash => &[],
        }
    }

    pub(crate) fn has_packages(self, python: &Path) -> bool {
        if self == Self::Flash {
            return true;
        }
        let mut check = Command::new(python);
        quiet_console(&mut check);
        if self.managed().as_deref() == Some(python) {
            isolate(&mut check);
            check.arg("-I");
        }
        // Check the same backend modules as a fresh install, without importing
        // a framework, initializing Metal or loading the model.
        let code = backend_check(self.extras());
        check
            .args(["-c", &code])
            .output()
            .is_ok_and(|out| out.status.success())
    }

    pub fn prepare(self, mut progress: impl FnMut(&str)) -> Result<PathBuf> {
        if let Some(python) = self.python() {
            if self.has_packages(&python) {
                return Ok(python);
            }
            if external_python().is_some() || self.managed().is_none() {
                bail!(
                    "Missing {} dependencies in {}. Install the matching extras in your environment or use the managed runtime.",
                    self.name(),
                    python.display()
                );
            }
        }
        progress(&format!("Preparing the {} environment…", self.name()));
        ensure_profile(self, progress)
    }

    pub fn command(self) -> Command {
        let interpreter = self
            .python()
            .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "python" } else { "python3" }));
        let mut command = Command::new(&interpreter);
        quiet_console(&mut command);
        if self.managed().as_ref() == Some(&interpreter) {
            isolate(&mut command);
            // The executor starts its own worker interpreters with -m. Keep
            // checkout files out of those imports as well.
            command.env("PYTHONSAFEPATH", "1").arg("-I");
        }
        command
    }
}

/// Resolve the same environment for a direct serve, a background launch and
/// a settings restart. Never export a managed path as ACEMUSIC_PYTHON, which
/// would pin subsequent restarts to the original model.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    pub executor: Profile,
}

impl Launch {
    pub fn resolve(options: &serde_json::Value, saved: &serde_json::Value) -> Self {
        let flash = options["commands"].is_string();
        let step = options["step-lm"].is_string()
            || options["step-dit"].is_string()
            || options["step-vae"].is_string();
        let model = options["model"].as_str().unwrap_or_else(|| {
            if step {
                crate::addons::STEP_MODEL
            } else if flash {
                "flash"
            } else {
                saved["model"].as_str().unwrap_or("flash")
            }
        });
        let profile = match model {
            crate::addons::STEP_MODEL if options["lm-backend"] == "vllm" => Profile::Step15Vllm,
            crate::addons::STEP_MODEL => Profile::Step15,
            "yue2" => Profile::Yue2,
            crate::addons::STEP10_MODEL => Profile::Step10,
            _ => Profile::Flash,
        };
        let force_torch = options["backend"].as_str().is_some_and(|v| v != "mlx")
            || options["audio-device"].is_string()
            || (profile != Profile::Flash
                && (options["lm-device"].is_string()
                    || options["lm-backend"].as_str().is_some_and(|v| v != "mlx")));
        let executor = if force_torch {
            profile
        } else if profile == Profile::Step15
            && options["lm-backend"].is_null()
            && options["staged"].is_null()
            && saved["mode"] != "off"
            && env::var("ACEMUSIC_AUTO_CONFIG").as_deref() != Ok("0")
            && Self::automatic_vllm()
        {
            Profile::Step15Vllm
        } else {
            profile.preferred()
        };
        Self { executor }
    }

    fn automatic_vllm() -> bool {
        // Keep explicit device choices and low-memory staging independent of vLLM.
        cfg!(target_os = "linux")
            && crate::hardware::detect().gpu().is_some_and(|gpu| {
                gpu.vendor == "nvidia"
                    && gpu.free_bytes.unwrap_or(gpu.total_bytes) >= 24 * 1024_u64.pow(3)
            })
            && Profile::Step15Vllm.available()
    }

    pub fn prepare(&self, progress: impl FnMut(&str)) -> Result<()> {
        self.executor.prepare(progress)?;
        Ok(())
    }
}

/// Do not inherit Python import overrides from a caller's shell or notebook.
pub fn isolate(command: &mut Command) {
    host_environment(command);
    for key in ["PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "CONDA_PREFIX"] {
        command.env_remove(key);
    }
    command.env("PYTHONNOUSERSITE", "1").env("PYTHONUTF8", "1");
}

/// Prepare a uv command that passes `--managed-python`. uv reads `UV_PYTHON_PREFERENCE` as
/// `--python-preference` and refuses the two together, whatever the preference's value, so a
/// user who sets it in their shell would see every setup stop. `--managed-python` already
/// says which interpreters to use, so the preference is dropped for this command only.
fn managed_python(command: &mut Command) {
    command.env_remove("UV_PYTHON_PREFERENCE");
}

/// Child console windows are not useful inside a desktop setup screen on Windows.
/// Children also get the system's environment rather than the AppImage's.
pub fn quiet_console(command: &mut Command) {
    host_environment(command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
}

/// Variables the AppImage runtime sets to describe itself.
const APPIMAGE_VARIABLES: [&str; 4] = ["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

/// Start a system program with the system's environment when this program runs from an
/// AppImage.
///
/// The AppImage's start script points `LD_LIBRARY_PATH`, `PATH`, `XDG_DATA_DIRS`, the GTK,
/// GIO and GStreamer module paths and similar variables into its mounted folder, so the
/// bundled libraries are found first. Programs started from here (uv, its installer's curl,
/// Python, the service and its workers) would load those libraries instead of their own and
/// fail, for example curl with an older bundled libnghttp2. Every entry inside the mount is
/// dropped; what the variables held before stays.
pub fn host_environment(command: &mut Command) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let Some(appdir) = env::var("APPDIR").ok().filter(|dir| !dir.is_empty()) else {
        return;
    };
    let variables = env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)));
    for (key, value) in outside_appimage(&appdir, variables) {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
}

/// The changes `host_environment` makes: a new value, or `None` to remove the variable.
fn outside_appimage(
    appdir: &str,
    variables: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, Option<String>)> {
    let appdir = appdir.trim_end_matches('/');
    if appdir.is_empty() {
        return Vec::new();
    }
    let inside = |entry: &str| {
        entry
            .strip_prefix(appdir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let mut changes = Vec::new();
    for (key, value) in variables {
        if APPIMAGE_VARIABLES.contains(&key.as_str()) {
            changes.push((key, None));
            continue;
        }
        if !value.split(':').any(inside) {
            continue;
        }
        // An empty entry is one the start script made when the variable was unset before.
        let kept: Vec<&str> = value
            .split(':')
            .filter(|entry| !entry.is_empty() && !inside(entry))
            .collect();
        changes.push((key, Some(kept.join(":")).filter(|value| !value.is_empty())));
    }
    changes
}

/// Stream both pipes while the child runs, so dependency downloads cannot deadlock
/// behind a full stderr buffer and the desktop can show the same output as the CLI.
pub fn run(command: &mut Command, progress: &mut impl FnMut(&str)) -> Result<()> {
    quiet_console(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start the requested program")?;
    let (sender, receiver) = mpsc::channel();
    let readers: Vec<Box<dyn std::io::Read + Send>> = vec![
        Box::new(child.stdout.take().context("Missing setup stdout")?),
        Box::new(child.stderr.take().context("Missing setup stderr")?),
    ];
    for reader in readers {
        let sender = sender.clone();
        thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                match line {
                    Ok(line) => {
                        let _ = sender.send(line);
                    }
                    Err(_) => break,
                }
            }
        });
    }
    drop(sender);
    for line in receiver {
        progress(&line);
    }
    let status = child.wait()?;
    if !status.success() {
        bail!(
            "Command failed ({status}). See the output above; retry after fixing the reported error."
        );
    }
    Ok(())
}

fn uv_compatible(program: &Path) -> bool {
    let mut command = Command::new(program);
    quiet_console(&mut command);
    let Ok(output) = command.arg("--version").output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let Some(version) = text
        .strip_prefix("uv ")
        .and_then(|s| s.split_whitespace().next())
    else {
        return false;
    };
    at_least(version, UV_VERSION)
}

/// Whether a uv version ("0.13.12") is the minimum one or newer.
fn at_least(version: &str, minimum: &str) -> bool {
    let parts = |text: &str| -> Vec<u32> {
        text.split('.')
            .take(3)
            .filter_map(|s| s.parse().ok())
            .collect()
    };
    let (version, minimum) = (parts(version), parts(minimum));
    version.len() == 3 && version >= minimum
}

pub(crate) fn find_uv(root: &Path, progress: &mut impl FnMut(&str)) -> Result<PathBuf> {
    let name = if cfg!(windows) { "uv.exe" } else { "uv" };
    if let Some(path) = env::var_os("ACEMUSIC_UV") {
        let path = PathBuf::from(path);
        if !uv_compatible(&path) {
            bail!("ACEMUSIC_UV must point to uv {UV_VERSION} or newer");
        }
        return Ok(path);
    }
    let mut candidates: Vec<PathBuf> = env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).map(|p| p.join(name)).collect())
        .unwrap_or_default();
    // A GUI launched by Finder does not normally inherit the user's terminal PATH.
    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        candidates.push(PathBuf::from(home).join(".local/bin").join(name));
    }
    let private = root.join("tools").join(name);
    candidates.push(private.clone());
    for candidate in candidates {
        if uv_compatible(&candidate) {
            progress(&format!("Using uv: {}", candidate.display()));
            return Ok(candidate);
        }
    }
    progress("Installing uv for ACE Music (shell configuration stays unchanged)…");
    let extension = if cfg!(windows) { "ps1" } else { "sh" };
    let url = format!("https://astral.sh/uv/{UV_VERSION}/install.{extension}");
    let script = ureq::get(&url)
        .call()
        .context("Could not download the official uv installer")?
        .body_mut()
        .read_to_string()?;
    let installer = root.join(format!("install-uv.{extension}"));
    fs::write(&installer, script)?;
    let mut command = if cfg!(windows) {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]);
        command
    } else {
        Command::new("sh")
    };
    command
        .arg(&installer)
        .env("UV_UNMANAGED_INSTALL", root.join("tools"));
    run(&mut command, progress)?;
    fs::remove_file(installer)?;
    if !uv_compatible(&private) {
        bail!("uv installation did not produce a usable executable");
    }
    Ok(private)
}

fn extras(os: &str, arch: &str) -> Result<Vec<&'static str>> {
    match (os, arch) {
        ("macos", "aarch64") => Ok(vec!["mlx"]),
        ("windows", "x86_64") => Ok(vec!["vllm"]),
        ("linux", "x86_64") => Ok(vec!["pytorch", "vllm"]),
        _ => bail!(
            "Automatic setup supports Apple silicon and Windows/Linux x64 with NVIDIA GPUs. For another backend, prepare its environment and set ACEMUSIC_PYTHON."
        ),
    }
}

/// The interpreter the managed environment is created with.
///
/// The Windows and Linux dependency set is the CUDA one, whose Windows vLLM wheel is CPython
/// 3.13 x64 only; that is also the platform limit `pyproject.toml` declares for Windows.
const MANAGED_PYTHON: &str = "3.13";

/// The ROCm build of vLLM that setup installs for an AMD GPU on Linux, and its wheel index.
///
/// This is the build docs/INSTALL.md names for the manual route. It brings its own ROCm
/// PyTorch and AITER, so neither the CUDA packages of `uv.lock` nor a system ROCm is needed.
const ROCM_VLLM: &str = "vllm==0.34.0rc1.dev1108+gf8b29fab4.rocm100";
const ROCM_VLLM_INDEX: &str =
    "https://wheels.vllm.ai/rocm/f8b29fab414884206460fe63b983ca34fc6e3e9b/rocm100/";
/// The ROCm vLLM wheel is built for CPython 3.14 only.
const ROCM_PYTHON: &str = "3.14";

/// Where to turn when the automatic ROCm installation fails: the same environment by hand.
const MANUAL_ROCM: &str = "Installing the ROCm environment failed. Run setup again to retry, or \
     prepare the environment by hand as the AMD GPU section of docs/INSTALL.md shows and point \
     ACEMUSIC_PYTHON at its interpreter; the program then uses it and skips setup";

/// Whether setup prepares the ROCm environment instead of the locked CUDA one.
fn rocm_setup(os: &str, vendor: Option<&str>) -> bool {
    os == "linux" && vendor == Some("amd")
}

/// What an AMD GPU means for automatic setup on Windows.
///
/// On Linux an AMD GPU gets the ROCm vLLM environment (`rocm_setup`). On Windows there is no
/// vLLM build at all, so the language model runs on the captured-graph runtime
/// (`--lm-backend nanovllm`) with the ROCm build of PyTorch, whose Windows wheels are CPython
/// 3.14 x64 — outside the locked Windows resolution. That combination cannot be prepared by
/// `uv sync --frozen`, so setup stops before downloading several GB and names the manual
/// steps instead of reporting an environment that cannot start the card.
fn refuse_cuda_for_amd(os: &str, vendor: Option<&str>) -> Result<()> {
    if vendor != Some("amd") {
        return Ok(());
    }
    if os == "windows" {
        bail!(
            "Automatic setup installs the NVIDIA CUDA environment, but this computer's GPU is an AMD \
             Radeon. On Windows the language model runs on the captured-graph runtime \
             (--lm-backend nanovllm) and the DiT and decoder on PyTorch, both from the ROCm build of \
             PyTorch (torch 2.14.0+rocm10.1.0, CPython 3.14 x64), which the locked Windows \
             resolution does not carry. Prepare that environment, then point ACEMUSIC_PYTHON at its \
             interpreter; see the AMD GPU sections of docs/INSTALL.md."
        );
    }
    Ok(())
}

/// The C compiler Triton will use, chosen the way Triton chooses it: `CC`, else gcc, else clang.
fn c_compiler() -> Option<PathBuf> {
    if let Some(cc) = env::var_os("CC").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(cc));
    }
    let paths: Vec<PathBuf> = env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).collect())
        .unwrap_or_default();
    ["gcc", "clang"].iter().find_map(|name| {
        paths
            .iter()
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// Stop before downloading anything when Triton could not build its kernels on this machine.
///
/// The language model's Linux kernels are Triton kernels (vLLM's), and
/// Triton compiles a small C launcher with the system C compiler the first time a kernel runs.
/// A desktop Linux install often has neither a compiler nor the C library headers, and the
/// service then fails only after several GB were downloaded and the models were loading. The
/// check compiles `#include <stdlib.h>` the way that launcher needs to.
fn require_c_compiler() -> Result<()> {
    const INSTALL: &str = "Install one, then run setup again: `sudo apt install gcc` on Ubuntu \
         and Debian, `sudo dnf install gcc` on Fedora, `sudo pacman -S gcc` on Arch.";
    let Some(compiler) = c_compiler() else {
        bail!(
            "No C compiler was found. The language model's kernels are built with Triton, which \
             compiles a small C program with gcc or clang the first time it runs. {INSTALL}"
        );
    };
    let mut probe = Command::new(&compiler);
    quiet_console(&mut probe);
    let child = probe
        .args(["-fsyntax-only", "-x", "c", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let output = child.and_then(|mut child| {
        use std::io::Write;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(b"#include <stdlib.h>\nint main(void) { return 0; }\n")?;
        }
        child.wait_with_output()
    });
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => bail!(
            "{} cannot compile a C program here: {}. The language model's kernels are built with \
             Triton, which needs a C compiler and the C library headers. {INSTALL}",
            compiler.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => bail!(
            "{} could not be started ({error}). The language model's kernels are built with \
             Triton, which needs a C compiler. {INSTALL}",
            compiler.display()
        ),
    }
}

/// What a Moore Threads GPU means for automatic setup.
///
/// Automatic setup installs the locked NVIDIA CUDA environment, which no MUSA card can use.
/// The MUSA build of PyTorch, vLLM and MATE is published on Moore Threads' own wheel index and
/// does not follow this project's lock, so setup stops before downloading several GB and names
/// the document that has the manual steps.
fn refuse_musa(name: Option<&str>) -> Result<()> {
    let Some(name) = name else {
        return Ok(());
    };
    bail!(
        "Automatic setup installs the NVIDIA CUDA environment, but this computer's GPU is a \
         Moore Threads card ({name}). Its PyTorch, vLLM and MATE packages come from Moore \
         Threads' own wheel index, which this installer does not use. Prepare that environment \
         with pip, then point ACEMUSIC_PYTHON at its interpreter; the steps are in docs/MUSA.md."
    );
}

/// Explicit base setup stays independent of all downloaded model directories.
pub fn ensure(progress: impl FnMut(&str)) -> Result<PathBuf> {
    ensure_profile(Profile::Flash, progress)
}

fn ensure_profile(profile: Profile, mut progress: impl FnMut(&str)) -> Result<PathBuf> {
    let root = root();
    let base = profile.base(&root);
    let platform = extras(env::consts::OS, env::consts::ARCH)?;
    let hardware = crate::hardware::detect();
    refuse_musa(hardware.musa().map(|gpu| gpu.name.as_str()))?;
    let vendor = hardware.gpu().map(|gpu| gpu.vendor);
    refuse_cuda_for_amd(env::consts::OS, vendor)?;
    let rocm = rocm_setup(env::consts::OS, vendor);
    if profile == Profile::Step15Vllm && cfg!(target_os = "macos") {
        bail!("ACE-Step vLLM requires a supported GPU. Use Transformers on Apple silicon.");
    }
    let extras = if profile == Profile::Flash {
        platform
    } else {
        profile.extras().to_vec()
    };
    // The Windows and Linux environment is the CUDA one: several GB that only an NVIDIA
    // GPU can use. Check before downloading it on an AMD or GPU-less machine.
    if !cfg!(target_os = "macos") && hardware.gpus.is_empty() {
        let looked = if cfg!(windows) {
            "nvidia-smi did not answer and no AMD adapter is among the display adapters"
        } else {
            "nvidia-smi did not answer and no AMD card is in /sys/class/drm"
        };
        bail!(
            "Automatic setup installs the NVIDIA CUDA environment, but no GPU was found: {looked}. \
             With an AMD GPU the language model runs on the captured-graph runtime \
             (--lm-backend nanovllm) and the audio models on the ROCm build of PyTorch: set \
             ACEMUSIC_PYTHON to the interpreter that has PyTorch, then pass --lm-backend \
             nanovllm. Other devices use the C++ backend from a source checkout."
        );
    }
    // Only the ROCm route is checked: it is the one verified to stop without a compiler, and
    // the NVIDIA and macOS setups stay as they were.
    if rocm {
        require_c_compiler()?;
    }
    fs::create_dir_all(&root)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("setup.lock"))?;
    // A second GUI or terminal waits for the first setup and then reuses its result.
    let mut announced = false;
    loop {
        match lock.try_lock_exclusive() {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if !announced {
                    progress("Waiting for the other environment setup to finish…");
                    announced = true;
                }
                thread::sleep(Duration::from_millis(200));
            }
            Err(error) => return Err(error.into()),
        }
    }
    let ready = ready_at(&base);
    if let Some(ref python) = ready
        && profile.has_packages(python)
    {
        progress("Python environment is ready; reusing installed dependencies.");
        return Ok(python.clone());
    }
    // A damaged published installation may still be in use. Repair it in
    // a fresh directory and publish that path only after all checks pass.
    let revision = base.join(REVISION);
    let directory = if ready.is_some() || revision.join("active").exists() {
        revision.join(uuid::Uuid::new_v4().to_string())
    } else {
        revision.clone()
    };
    let venv_path = directory.join("venv");
    // An install can finish without its marker being saved (the client was closed, the disk
    // was full). The environment is then complete, so check it before asking uv to sync.
    let existing = interpreter(&venv_path);
    if ready.is_none()
        && existing.is_file()
        && validate_python(&existing, &directory, &extras).is_ok()
    {
        fs::write(directory.join("ready"), REVISION)?;
        progress(
            "Existing Python environment verified; restored its ready marker without reinstalling.",
        );
        return Ok(existing);
    }
    let uv = find_uv(&root, &mut progress)?;
    let project = directory.join("project");
    fs::create_dir_all(&project)?;
    tar::Archive::new(GzDecoder::new(ARCHIVE)).unpack(&project)?;
    let python_version = if rocm { ROCM_PYTHON } else { MANAGED_PYTHON };
    if rocm {
        // The ROCm route of docs/INSTALL.md: an interpreter of the wheel's Python version,
        // the ROCm vLLM build (with its ROCm PyTorch), then the locked packages without
        // removing those two.
        progress(&format!(
            "Preparing Python {ROCM_PYTHON} and the ROCm build of vLLM for the AMD GPU…"
        ));
        let mut venv = Command::new(&uv);
        isolate(&mut venv);
        managed_python(&mut venv);
        venv.args([
            "venv",
            "--clear",
            "--python",
            ROCM_PYTHON,
            "--managed-python",
        ])
        .arg(&venv_path)
        .env("UV_PYTHON_INSTALL_DIR", root.join("python"))
        .env("UV_PYTHON_DOWNLOADS", "automatic");
        run(&mut venv, &mut progress)?;
        let mut vllm = Command::new(&uv);
        isolate(&mut vllm);
        vllm.args(["pip", "install", "--python"])
            .arg(interpreter(&venv_path))
            .args([ROCM_VLLM, "--extra-index-url", ROCM_VLLM_INDEX]);
        run(&mut vllm, &mut progress).context(MANUAL_ROCM)?;
    }
    progress(&format!(
        "Preparing Python {python_version} and the inference dependencies…"
    ));
    let mut sync = Command::new(uv);
    isolate(&mut sync);
    managed_python(&mut sync);
    sync.current_dir(&project)
        .args([
            "sync",
            "--python",
            python_version,
            "--managed-python",
            "--no-dev",
            "--no-editable",
        ])
        .env("UV_PROJECT_ENVIRONMENT", &venv_path)
        .env("UV_PYTHON_INSTALL_DIR", root.join("python"))
        .env("UV_PYTHON_DOWNLOADS", "automatic");
    if rocm {
        // Keep the ROCm vLLM and PyTorch installed above.
        sync.arg("--inexact");
    }
    // Published clients install exactly the dependency set tested with their sources: the
    // packages and the URLs uv.lock names. --frozen takes them as they are. --locked would
    // first resolve again with the user's own uv configuration, and a PyPI mirror set as
    // the default index there (common in China) makes that resolution slow and then fails
    // it, because the lock names pypi.org. CI checks that uv.lock matches pyproject.toml.
    sync.arg("--frozen");
    for extra in &extras {
        // ROCm provides its own vLLM and Torch wheels. Never resolve the CUDA
        // Torch dependency from a standard extra over an AMD installation.
        let name = match (rocm, *extra) {
            (true, "yue2") => "yue2-rocm",
            (true, "step10") => "step10",
            (true, "step15") => "step15-rocm",
            (true, _) => continue,
            (false, name) => name,
        };
        sync.args(["--extra", name]);
    }
    let synced = run(&mut sync, &mut progress);
    if rocm {
        synced.context(MANUAL_ROCM)?;
    } else {
        synced?;
    }
    let python = interpreter(&venv_path);
    validate_python(&python, &directory, &extras)?;
    progress("Python environment verified.");
    // Only successful installs are reusable. A failed/interrupted setup is retried.
    fs::write(directory.join("ready"), REVISION)?;
    if directory != revision {
        let temporary = revision.join("active.tmp");
        fs::write(
            &temporary,
            directory.file_name().unwrap().to_string_lossy().as_bytes(),
        )?;
        fs::rename(temporary, revision.join("active"))?;
    }
    progress("Environment ready. Models will load when the service starts.");
    Ok(python)
}

/// Probe package metadata only. Use explicit exits so Python -O cannot
/// disable the checks when an external environment is reused.
fn backend_check(extras: &[&str]) -> String {
    let mut packages = Vec::new();
    if extras.contains(&"mlx") {
        packages.extend(["mlx", "mlx_lm", "mlx_dspark", "pypinyin", "tiktoken"]);
    }
    if extras.contains(&"pytorch") || extras.contains(&"vllm") {
        packages.push("torch");
    }
    if extras.contains(&"vllm") {
        packages.push("vllm");
    }
    if extras.contains(&"step15") {
        packages.extend(["torch", "diffusers"]);
    }
    if extras.contains(&"step10") {
        packages.push("pypinyin");
    }
    if extras.contains(&"yue2") {
        packages.extend(["torch", "tiktoken"]);
    }
    let version_check = if extras.contains(&"step15") {
        "if version('diffusers') != '0.43.0': raise SystemExit('Incompatible Diffusers')"
    } else {
        ""
    };
    format!(
        "from importlib.util import find_spec\n\
         from importlib.metadata import version\n\
         missing = [name for name in {packages:?} if find_spec(name) is None]\n\
         if missing: raise SystemExit('missing backend packages: ' + ', '.join(missing))\n\
         {version_check}"
    )
}

/// Check an environment without loading a model or allocating GPU memory: the executor and
/// its core dependencies import, and the packages of this platform's backends are installed.
fn validate_python(python: &Path, directory: &Path, extras: &[&str]) -> Result<()> {
    let code = format!(
        "import acemusic.engine, numpy, scipy, soundfile, transformers\n{}",
        backend_check(extras)
    );
    let mut check = Command::new(python);
    isolate(&mut check);
    quiet_console(&mut check);
    let output = check
        .current_dir(directory)
        .args(["-I", "-c", &code])
        .output()?;
    if !output.status.success() {
        bail!(
            "Python environment verification failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(appdir: &str, variables: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        outside_appimage(
            appdir,
            variables
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string())),
        )
    }

    #[test]
    fn children_of_an_appimage_get_the_system_environment() {
        let appdir = "/tmp/.mount_ACE_Mu1x2y3/";
        let found = changes(
            appdir,
            &[
                ("LD_LIBRARY_PATH", "/tmp/.mount_ACE_Mu1x2y3/usr/lib:"),
                (
                    "PATH",
                    "/tmp/.mount_ACE_Mu1x2y3/usr/bin:/usr/local/bin:/usr/bin",
                ),
                (
                    "XDG_DATA_DIRS",
                    "/tmp/.mount_ACE_Mu1x2y3/usr/share:/usr/share::/usr/local/share",
                ),
                (
                    "GDK_PIXBUF_MODULE_FILE",
                    "/tmp/.mount_ACE_Mu1x2y3/usr/lib/gdk-pixbuf/loaders.cache",
                ),
                ("GST_PLUGIN_SYSTEM_PATH", "/tmp/.mount_ACE_Mu1x2y3"),
                ("APPDIR", "/tmp/.mount_ACE_Mu1x2y3"),
                ("APPIMAGE", "/home/user/ACE Music.AppImage"),
                ("ARGV0", "./ACE Music.AppImage"),
                ("OWD", "/home/user"),
                // Untouched: nothing inside the mount, or only a name that starts alike.
                ("HOME", "/home/user"),
                ("OTHER", "/tmp/.mount_ACE_Mu1x2y3-other/lib"),
                ("GDK_BACKEND", "x11"),
            ],
        );
        let expected = [
            ("LD_LIBRARY_PATH", None),
            ("PATH", Some("/usr/local/bin:/usr/bin")),
            ("XDG_DATA_DIRS", Some("/usr/share:/usr/local/share")),
            ("GDK_PIXBUF_MODULE_FILE", None),
            ("GST_PLUGIN_SYSTEM_PATH", None),
            ("APPDIR", None),
            ("APPIMAGE", None),
            ("ARGV0", None),
            ("OWD", None),
        ]
        .map(|(key, value)| (key.to_string(), value.map(str::to_string)));
        assert_eq!(found, expected);
    }

    #[test]
    fn the_original_library_path_stays_for_children() {
        let found = changes(
            "/tmp/.mount_x",
            &[("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib:/opt/cuda/lib64")],
        );
        assert_eq!(
            found,
            [(
                "LD_LIBRARY_PATH".to_string(),
                Some("/opt/cuda/lib64".to_string())
            )]
        );
    }

    #[test]
    fn nothing_changes_without_a_mount_folder() {
        assert!(changes("", &[("PATH", "/usr/bin")]).is_empty());
        assert!(changes("/", &[("PATH", "/usr/bin")]).is_empty());
    }

    #[test]
    fn a_uv_older_than_the_lock_file_needs_is_not_used() {
        // uv.lock is format revision 5, written by uv 0.12.22 and later.
        assert!(at_least(UV_VERSION, "0.12.22"));
        for older in ["0.9.27", "0.12.21", "0.8.13"] {
            assert!(!at_least(older, UV_VERSION), "{older}");
        }
        assert!(at_least(UV_VERSION, UV_VERSION));
        assert!(at_least("0.14.0", UV_VERSION));
        assert!(at_least("1.0.0", UV_VERSION));
        assert!(!at_least("0.13", UV_VERSION));
        let lock = include_str!("../../../../uv.lock");
        assert!(lock.lines().any(|line| line == "revision = 5"));
    }

    #[test]
    fn platform_dependencies_preserve_existing_backend_choices() {
        assert_eq!(extras("macos", "aarch64").unwrap(), ["mlx"]);
        assert_eq!(extras("windows", "x86_64").unwrap(), ["vllm"]);
        assert_eq!(extras("linux", "x86_64").unwrap(), ["pytorch", "vllm"]);
        assert!(extras("macos", "x86_64").is_err());
    }

    #[test]
    fn an_amd_gpu_gets_rocm_on_linux_and_stops_on_windows() {
        // The locked Windows resolution has no ROCm PyTorch, so setup must say so before
        // downloading there, naming the runtime that does work. On Linux setup installs the
        // ROCm build of vLLM instead of the CUDA environment.
        let windows = refuse_cuda_for_amd("windows", Some("amd"))
            .unwrap_err()
            .to_string();
        assert!(windows.contains("--lm-backend nanovllm"), "{windows}");
        assert!(windows.contains("ACEMUSIC_PYTHON"), "{windows}");
        assert!(refuse_cuda_for_amd("linux", Some("amd")).is_ok());
        assert!(rocm_setup("linux", Some("amd")));
        assert!(!rocm_setup("windows", Some("amd")));
        // NVIDIA, Apple silicon and an unknown vendor keep the locked environment.
        for vendor in [Some("nvidia"), Some("apple"), Some("intel"), None] {
            assert!(refuse_cuda_for_amd("windows", vendor).is_ok());
            assert!(refuse_cuda_for_amd("linux", vendor).is_ok());
            assert!(!rocm_setup("linux", vendor));
        }
    }

    #[test]
    fn the_rocm_vllm_build_is_the_one_install_md_names() {
        // Setup and the manual route must install the same build; the doc is what users read.
        let install = include_str!("../../../../docs/INSTALL.md");
        let version = ROCM_VLLM.strip_prefix("vllm==").unwrap();
        assert!(install.contains(version), "{version}");
        assert!(install.contains(ROCM_VLLM_INDEX), "{ROCM_VLLM_INDEX}");
        assert!(install.contains(&format!("--python {ROCM_PYTHON}")));
    }

    #[test]
    fn a_musa_gpu_refuses_the_cuda_environment() {
        // The MUSA wheels come from Moore Threads' own index and do not follow this project's
        // lock, so setup must stop before downloading the CUDA environment and name the
        // document with the manual steps.
        let message = refuse_musa(Some("MTT S5000")).unwrap_err().to_string();
        assert!(message.contains("MTT S5000"), "{message}");
        assert!(message.contains("ACEMUSIC_PYTHON"), "{message}");
        assert!(message.contains("docs/MUSA.md"), "{message}");
        // Every other machine keeps the automatic setup.
        assert!(refuse_musa(None).is_ok());
    }

    #[test]
    fn the_managed_interpreter_matches_the_locked_windows_resolution() {
        // `[tool.uv] environments` in pyproject.toml limits the Windows resolution to 3.13; a
        // different value here would leave `uv sync --frozen` no Windows packages to install.
        assert_eq!(MANAGED_PYTHON, "3.13");
    }

    #[test]
    fn selections_do_not_leak_across_models() {
        use serde_json::json;
        let saved = json!({"model": "ace-step-1.5"});
        for (cli, executor) in [
            (
                json!({"backend":"pytorch", "lm-backend":"transformers"}),
                Profile::Step15,
            ),
            (json!({"model":"ace-step-1.0"}), Profile::Step10.preferred()),
            (json!({"model":"yue2", "audio-device":"cpu"}), Profile::Yue2),
            (json!({"lm-backend":"vllm"}), Profile::Step15Vllm),
            (json!({"model":"flash"}), Profile::Flash),
            (json!({"commands":"custom"}), Profile::Flash),
            (json!({"model":"yue2"}), Profile::Yue2.preferred()),
        ] {
            assert_eq!(Launch::resolve(&cli, &saved).executor, executor);
        }
    }

    #[cfg(unix)]
    #[test]
    fn sharing_the_base_python_does_not_merge_venvs() {
        use std::os::unix::fs::symlink;
        let root = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let first = root.join("a/python");
        let second = root.join("b/python");
        for path in [&first, &second] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(env::current_exe().unwrap(), path).unwrap();
        }
        assert!(!same_interpreter(&first, &second));
        assert!(same_interpreter(&first, &root.join("b/../a/python")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn step15_reuses_only_a_verified_vllm_environment_and_prefers_its_own() {
        let root = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let prepare = |profile: Profile, revision: &str| {
            let base = profile.base(&root);
            let python = interpreter(&environment(&base));
            fs::create_dir_all(python.parent().unwrap()).unwrap();
            fs::write(&python, b"fixture").unwrap();
            fs::write(base.join(REVISION).join("ready"), revision).unwrap();
            python
        };
        prepare(Profile::Step15Vllm, "outdated");
        assert_eq!(Profile::Step15.managed_at(&root), None);
        let vllm = prepare(Profile::Step15Vllm, REVISION);
        assert_eq!(Profile::Step15.managed_at(&root).as_ref(), Some(&vllm));
        assert_eq!(Profile::Yue2.managed_at(&root), None);
        let step = prepare(Profile::Step15, REVISION);
        assert_eq!(Profile::Step15.managed_at(&root), Some(step));
        assert_eq!(Profile::Step15Vllm.managed_at(&root), Some(vllm));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn readiness_requires_both_verified_marker_and_interpreter() {
        let root = env::temp_dir().join(format!("acemusic-runtime-{}", uuid::Uuid::new_v4()));
        let python = interpreter(&environment(&root));
        fs::create_dir_all(python.parent().unwrap()).unwrap();
        fs::write(&python, b"fixture").unwrap();
        assert!(ready_at(&root).is_none());
        fs::write(root.join(REVISION).join("ready"), "old revision").unwrap();
        assert!(ready_at(&root).is_none());
        fs::write(root.join(REVISION).join("ready"), REVISION).unwrap();
        assert_eq!(ready_at(&root), Some(python.clone()));
        fs::remove_file(python).unwrap();
        assert!(ready_at(&root).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_ready_managed_runtime_beats_an_inherited_conda_environment() {
        // Issue #65: `service start` from a conda-activated shell resolved the
        // conda base interpreter, which has no `acemusic` package, instead of
        // the ready managed runtime.
        let ready = PathBuf::from("/runtime/venv/Scripts/python.exe");
        let conda = PathBuf::from("/miniconda3/python.exe");
        assert_eq!(
            choose_python(None, Some(ready.clone()), Some(conda.clone())),
            Some(ready)
        );
        // The checkout's own environment still runs the checkout's code, and an
        // activated environment remains the fallback before any download.
        let venv = PathBuf::from("/checkout/.venv/Scripts/python.exe");
        assert_eq!(
            choose_python(
                Some(venv.clone()),
                Some(PathBuf::from("/runtime/venv/Scripts/python.exe")),
                Some(conda.clone())
            ),
            Some(venv)
        );
        assert_eq!(choose_python(None, None, Some(conda.clone())), Some(conda));
        assert_eq!(choose_python(None, None, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn sibling_python_requires_a_matching_acemusic_wheel() {
        use std::os::unix::fs::PermissionsExt;
        let root = env::temp_dir().join(format!("acemusic-wheel-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let exe = root.join("acemusic");
        let python = root.join("python");
        assert_eq!(wheel_python_at(&exe), None);
        // An unrelated interpreter must not suppress managed setup.
        fs::write(&python, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&python, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(wheel_python_at(&exe), None);
        // A matching wheel remains supported. Check the actual probe arguments.
        fs::write(
            &python,
            format!(
                "#!/bin/sh\n[ \"$1\" = -I ] && [ \"$2\" = -c ] && \
                 [ \"$4\" = '{}' ] && case \"$3\" in *acemusic.engine*) exit 0;; esac\nexit 1\n",
                env!("CARGO_PKG_VERSION")
            ),
        )
        .unwrap();
        assert_eq!(wheel_python_at(&exe), Some(python));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_real_source_tree_counts_as_a_checkout() {
        let root = env::temp_dir().join(format!("acemusic-checkout-{}", uuid::Uuid::new_v4()));
        let nested = root.join("a/b");
        fs::create_dir_all(root.join("acemusic")).unwrap();
        fs::create_dir_all(&nested).unwrap();
        // A data folder named `acemusic` is not a checkout.
        assert_eq!(checkout_root_from(&nested), None);
        fs::write(root.join("acemusic/engine.py"), "").unwrap();
        assert_eq!(checkout_root_from(&nested), None);
        fs::write(root.join("pyproject.toml"), "").unwrap();
        assert_eq!(checkout_root_from(&nested), Some(root.clone()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_project_is_python_only_and_contains_web_and_engine() {
        let mut archive = tar::Archive::new(GzDecoder::new(ARCHIVE));
        let mut names = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            if name == "pyproject.toml" {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut entry, &mut text).unwrap();
                assert!(!text.contains("setuptools-rust"));
            }
            assert!(!name.contains("__pycache__") && !name.ends_with(".safetensors"));
            names.push(name);
        }
        assert!(names.iter().any(|n| n == "acemusic/engine.py"));
        assert!(names.iter().any(|n| n == "acemusic/data/examples.json"));
        // The page is compiled into this program; the Python environment does not need it.
        assert!(!names.iter().any(|n| n.starts_with("web/")));
    }
}
