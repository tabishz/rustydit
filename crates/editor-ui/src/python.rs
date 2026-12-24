//! Embedded CPython bridge (Phase 5), compiled only with the
//! `python` feature. Exposes the `rustedit` module to evaluated
//! code — `get_text`, `set_text`, `insert_text`, `selection`,
//! `set_selection`, `tabs`, `open_file`, `run_command`, `status` —
//! operating on a global [`BridgeState`] that the app snapshots
//! before each console evaluation and drains afterwards (see
//! `pybridge.rs` for the pure state and its apply semantics).
//!
//! Interpreter startup is guarded by a [`OnceLock`]: initialization
//! runs at most once, and any failure is reported as an `Err` string
//! for the console to display — never a panic or abort. The whole
//! module is absent from default builds, which need no Python.

use std::ffi::CString;
use std::sync::{Mutex, MutexGuard, OnceLock};

use pyo3::exceptions::PySyntaxError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use crate::pybridge::BridgeState;

/// The bridge the evaluated code sees (snapshotted per eval).
fn bridge_slot() -> &'static Mutex<BridgeState> {
    static SLOT: OnceLock<Mutex<BridgeState>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(BridgeState::empty()))
}

fn lock_bridge() -> MutexGuard<'static, BridgeState> {
    bridge_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Persistent eval globals (so definitions survive across console
/// lines), created during interpreter init.
fn globals_slot() -> &'static Mutex<Option<Py<PyDict>>> {
    static SLOT: OnceLock<Mutex<Option<Py<PyDict>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// One-shot interpreter initialization result (shared by all evals).
fn init_slot() -> &'static OnceLock<Result<(), String>> {
    static SLOT: OnceLock<Result<(), String>> = OnceLock::new();
    &SLOT
}

/// Builds the `rustedit` module against the global bridge and
/// registers it in `sys.modules` (so `import rustedit` works in
/// evaluated code) and in the persistent eval globals.
#[pymodule]
fn rustedit(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(get_text, module)?)?;
    module.add_function(wrap_pyfunction!(set_text, module)?)?;
    module.add_function(wrap_pyfunction!(insert_text, module)?)?;
    module.add_function(wrap_pyfunction!(selection, module)?)?;
    module.add_function(wrap_pyfunction!(set_selection, module)?)?;
    module.add_function(wrap_pyfunction!(tabs, module)?)?;
    module.add_function(wrap_pyfunction!(open_file, module)?)?;
    module.add_function(wrap_pyfunction!(run_command, module)?)?;
    module.add_function(wrap_pyfunction!(status, module)?)?;
    Ok(())
}

#[pyfunction]
fn get_text() -> String {
    lock_bridge().get_text().to_string()
}

#[pyfunction]
fn set_text(text: String) {
    lock_bridge().set_text(&text);
}

#[pyfunction]
fn insert_text(text: String) {
    lock_bridge().insert_text(&text);
}

#[pyfunction]
fn selection() -> (usize, usize) {
    lock_bridge().selection()
}

#[pyfunction]
fn set_selection(start: usize, end: usize) {
    lock_bridge().set_selection(start, end);
}

#[pyfunction]
fn tabs() -> Vec<String> {
    lock_bridge().tabs().to_vec()
}

#[pyfunction]
fn open_file(path: String) {
    lock_bridge().open_file(&path);
}

#[pyfunction]
fn run_command(id: String) {
    lock_bridge().run_command(&id);
}

#[pyfunction]
fn status(message: String) {
    lock_bridge().set_status(&message);
}

/// Initializes the interpreter exactly once (registering the
/// `rustedit` module), returning the cached result. Failures are
/// strings (shown in the console), never panics.
fn ensure_interpreter() -> Result<(), String> {
    init_slot()
        .get_or_init(|| {
            Python::initialize();
            Python::attach(|py| -> Result<(), String> {
                let module = PyModule::new(py, "rustedit")
                    .map_err(|e| format!("rustedit module create: {e}"))?;
                rustedit(&module).map_err(|e| format!("rustedit module: {e}"))?;
                let sys = py.import("sys").map_err(|e| format!("import sys: {e}"))?;
                sys.getattr("modules")
                    .map_err(|e| format!("sys.modules: {e}"))?
                    .set_item("rustedit", module.clone())
                    .map_err(|e| format!("register rustedit: {e}"))?;
                let globals = PyDict::new(py);
                globals
                    .set_item("rustedit", module)
                    .map_err(|e| format!("globals rustedit: {e}"))?;
                *globals_slot()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(globals.unbind());
                Ok(())
            })
        })
        .clone()
}

/// The outcome of one console evaluation: the display text
/// (captured stdout, an expression's `repr`, or a formatted error)
/// and the bridge state with every queued action still pending
/// for the app to apply.
#[derive(Debug)]
pub struct EvalOutcome {
    pub output: String,
    pub bridge: BridgeState,
}

/// Evaluates `code` against `snapshot`. Expression input prints
/// the `repr` of a non-`None` result (REPL-style); anything else
/// runs as statement(s). Stdout is captured and always restored.
/// Returns `Err` only when the interpreter itself could not start;
/// evaluation errors are returned as display text in the output.
pub fn run_eval(snapshot: BridgeState, code: &str) -> Result<EvalOutcome, String> {
    ensure_interpreter()?;
    *lock_bridge() = snapshot;
    let output = Python::attach(|py| eval_inner(py, code));
    let taken = std::mem::take(&mut *lock_bridge());
    Ok(EvalOutcome {
        output,
        bridge: taken,
    })
}

/// Runs one line of user code with `sys.stdout` redirected to a
/// `StringIO`, returning everything to display in the console.
fn eval_inner(py: Python<'_>, code: &str) -> String {
    let globals_py = {
        let guard = globals_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(|g| g.clone_ref(py))
    };
    let Some(globals_py) = globals_py else {
        return "Error: Python globals unavailable".to_string();
    };
    let globals = globals_py.bind(py);
    let Ok(code_c) = CString::new(code) else {
        return "Error: code contains a NUL byte".to_string();
    };
    let (old_stdout, buffer) = match redirect_stdout(py) {
        Ok(pair) => pair,
        Err(e) => return format!("Error: stdout redirect: {e}"),
    };
    // Expression first (REPL semantics); SyntaxError falls back to
    // statements. Any other error is real and shown as-is.
    let mut display = String::new();
    let mut error: Option<String> = None;
    match py.eval(&code_c, Some(globals), None) {
        Ok(value) => {
            if !value.is_none() {
                match value.repr() {
                    Ok(repr) => display.push_str(&repr.to_string()),
                    Err(e) => error = Some(format_exception(py, &e)),
                }
            }
        }
        Err(e) if e.is_instance_of::<PySyntaxError>(py) => {
            if let Err(e) = py.run(&code_c, Some(globals), None) {
                error = Some(format_exception(py, &e));
            }
        }
        Err(e) => error = Some(format_exception(py, &e)),
    }
    let captured = capture_stdout(py, &buffer);
    restore_stdout(py, &old_stdout);
    let mut out = captured;
    if !display.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&display);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    if let Some(error) = error {
        out.push_str(&error);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

fn redirect_stdout(py: Python<'_>) -> PyResult<(Bound<'_, pyo3::PyAny>, Bound<'_, pyo3::PyAny>)> {
    let io = py.import("io")?;
    let sys = py.import("sys")?;
    let old = sys.getattr("stdout")?;
    let buffer = io.call_method0("StringIO")?;
    sys.setattr("stdout", &buffer)?;
    Ok((old, buffer))
}

fn capture_stdout(py: Python<'_>, buffer: &Bound<'_, pyo3::PyAny>) -> String {
    buffer
        .call_method0("getvalue")
        .ok()
        .and_then(|v| v.extract::<String>().ok())
        .unwrap_or_else(|| {
            let _ = py;
            String::new()
        })
}

fn restore_stdout(py: Python<'_>, old: &Bound<'_, pyo3::PyAny>) {
    if let Ok(sys) = py.import("sys") {
        let _ = sys.setattr("stdout", old);
    }
}

/// Formats an exception one-liner style: `TypeName: message`.
fn format_exception(py: Python<'_>, err: &PyErr) -> String {
    let value = err.value(py);
    let type_name = value
        .get_type()
        .getattr("__name__")
        .ok()
        .and_then(|n| n.extract::<String>().ok())
        .unwrap_or_else(|| "Exception".to_string());
    let message = value.str().map_or_else(
        |_| err.to_string(),
        |s| s.to_string_lossy().trim().to_string(),
    );
    if message.is_empty() {
        type_name
    } else {
        format!("{type_name}: {message}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live-interpreter eval check. Needs a linkable libpython:
    /// with pyenv present this runs via
    /// `cargo test -p editor-ui --features python -- --ignored`
    /// (set `PYO3_PYTHON=$(which python3)` if auto-discovery
    /// cannot find your interpreter).
    #[test]
    #[ignore = "needs libpython; run: cargo test -p editor-ui --features python -- --ignored"]
    fn live_eval_expression_and_insert() {
        let snapshot = BridgeState::new("ab", vec![(1, 1)], Vec::new());
        let outcome = run_eval(snapshot.clone(), "1+1").expect("interpreter init");
        assert!(outcome.output.contains('2'), "output: {:?}", outcome.output);

        let outcome = run_eval(snapshot, "rustedit.insert_text('X')").expect("interpreter init");
        assert_eq!(outcome.bridge.get_text(), "aXb");
        let mut editor = editor_core::Editor::from_text("ab");
        editor.set_selection(editor_core::Selection::caret(1));
        let actions = outcome.bridge.clone().apply_to_editor(&mut editor);
        assert!(actions.text_changed);
        assert_eq!(editor.text(), "aXb");

        let outcome = run_eval(BridgeState::empty(), "1/0").expect("interpreter init");
        assert!(
            outcome.output.contains("ZeroDivisionError"),
            "output: {:?}",
            outcome.output
        );
    }
}
