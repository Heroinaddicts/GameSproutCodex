use std::path::Path;
use std::sync::Mutex;

use codex_arg0::Arg0DispatchPaths;
use codex_arg0::Arg0PathEntryGuard;
use codex_arg0::arg0_dispatch;
use tempfile::TempDir;

// Test constructors keep the guard in a static, which Rust does not drop at exit.
// Drop the alias lock and its directory before removing the enclosing home.
static ALIASES: Mutex<Option<(Arg0PathEntryGuard, TempDir)>> = Mutex::new(None);

extern "C" fn release_aliases() {
    let aliases = ALIASES.lock().unwrap_or_else(|error| error.into_inner()).take();
    drop(aliases);
}

pub struct TestBinaryDispatchGuard {
    paths: Arg0DispatchPaths,
}

impl TestBinaryDispatchGuard {
    pub fn paths(&self) -> &Arg0DispatchPaths {
        &self.paths
    }
}

impl Drop for TestBinaryDispatchGuard {
    fn drop(&mut self) {
        release_aliases();
    }
}

pub enum TestBinaryDispatchMode {
    DispatchArg0Only,
    Skip,
    InstallAliases,
}

pub fn configure_test_binary_dispatch<F>(
    codex_home_prefix: &str,
    classify: F,
) -> Option<TestBinaryDispatchGuard>
where
    F: FnOnce(&str, Option<&str>) -> TestBinaryDispatchMode,
{
    let mut args = std::env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let exe_name = Path::new(&argv0)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let argv1 = args.next();
    match classify(exe_name, argv1.as_deref().and_then(|arg| arg.to_str())) {
        TestBinaryDispatchMode::DispatchArg0Only => {
            let _ = arg0_dispatch();
            None
        }
        TestBinaryDispatchMode::Skip => None,
        TestBinaryDispatchMode::InstallAliases => {
            // Release checks reject helper binaries under the system temporary directory.
            let exe = std::env::current_exe()
                .unwrap_or_else(|error| panic!("failed to locate test binary: {error}"));
            let build_dir = exe
                .parent()
                .unwrap_or_else(|| panic!("test binary has no parent directory: {exe:?}"));
            let codex_home = match tempfile::Builder::new()
                .prefix(codex_home_prefix)
                .tempdir_in(build_dir)
            {
                Ok(codex_home) => codex_home,
                Err(error) => panic!("failed to create test CODEX_HOME: {error}"),
            };
            let previous_codex_home = std::env::var_os("CODEX_HOME");
            // Safety: this runs from a test ctor before test threads begin.
            unsafe {
                std::env::set_var("CODEX_HOME", codex_home.path());
            }

            let arg0 = arg0_dispatch();
            match previous_codex_home.as_ref() {
                Some(value) => unsafe {
                    std::env::set_var("CODEX_HOME", value);
                },
                None => unsafe {
                    std::env::remove_var("CODEX_HOME");
                },
            }

            let Some(arg0) = arg0 else {
                panic!("failed to configure arg0 dispatch aliases for test binary");
            };
            let paths = arg0.paths().clone();
            unsafe extern "C" {
                fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
            }
            // SAFETY: the callback uses only process-lifetime storage and no borrowed data.
            assert_eq!(unsafe { atexit(release_aliases) }, 0);
            let mut aliases = ALIASES.lock().unwrap_or_else(|error| error.into_inner());
            assert!(aliases.is_none(), "test aliases already installed");
            *aliases = Some((arg0, codex_home));
            Some(TestBinaryDispatchGuard { paths })
        }
    }
}
