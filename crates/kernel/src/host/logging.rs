//! Logging host functions for WASM plugins.
//!
//! Provides structured logging from plugins to the kernel's tracing system.
//!
//! The plugin's name on a line is the one the host knows it by (B366). The
//! name the plugin sends is not read: the parameter stays for the plugins
//! already built. What it says is one line of at most [`MAX_MESSAGE_BYTES`],
//! and nothing in it reads as the end of the line or as another name.

use std::fmt::Write as _;

use anyhow::Result;
use tracing::{debug, error, info, trace, warn};
use wasmtime::Linker;

use super::guest_range;
use super::trace::HostCallGuard;

use crate::plugin::{PluginState, WasmtimeExt};

/// The most of a message that is logged. The rest is cut, and the line says
/// how long the message was.
const MAX_MESSAGE_BYTES: usize = 8 * 1024;

/// The most of a level that is read: the longest there is has 5 bytes.
const MAX_LEVEL_BYTES: usize = 32;

/// At most `max` bytes of the guest string at `ptr`, up to a whole character,
/// with the length the plugin gave. `None` for a range outside its memory or
/// text that is not UTF-8. Only what is kept is read.
fn read_start(memory: &[u8], ptr: i32, len: i32, max: usize) -> Option<(&str, usize)> {
    let range = guest_range(ptr, len, memory.len()).ok()?;
    let whole = range.len();
    let bytes = &memory[range.start..range.start + whole.min(max)];
    match std::str::from_utf8(bytes) {
        Ok(text) => Some((text, whole)),
        // Only the character the cut fell inside is missing its end.
        Err(e) if whole > max && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()])
                .ok()
                .map(|text| (text, whole))
        }
        Err(_) => None,
    }
}

/// `text` as part of one line: control characters, line separators and the
/// marks that reorder text are written out, and `plugin=` does not read as
/// the name the host puts on the line.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = c.is_control()
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if hidden {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out.replace("plugin=", "plugin\\=")
}

/// Register logging host functions.
pub fn register_logging_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    linker
        .func_wrap(
            "trovato:kernel/logging",
            "log",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             level_ptr: i32,
             level_len: i32,
             _plugin_ptr: i32,
             _plugin_len: i32,
             message_ptr: i32,
             message_len: i32| {
                let _trace = HostCallGuard::new(&caller, "trovato:kernel/logging", "log");
                let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                    error!("plugin missing memory export");
                    return;
                };

                let plugin = caller.data().plugin_name.as_str();
                let data = memory.data(&caller);
                let level = read_start(data, level_ptr, level_len, MAX_LEVEL_BYTES)
                    .map_or("info", |(level, _)| level);
                let message = match read_start(data, message_ptr, message_len, MAX_MESSAGE_BYTES) {
                    None => "<invalid message>".to_string(),
                    Some((text, whole)) => {
                        let mut line = one_line(text);
                        if whole > MAX_MESSAGE_BYTES {
                            // Writing to a `String` cannot fail.
                            let _ = write!(line, " [cut: {whole} bytes]");
                        }
                        line
                    }
                };

                match level {
                    "trace" => trace!(plugin = %plugin, "{}", message),
                    "debug" => debug!(plugin = %plugin, "{}", message),
                    "info" => info!(plugin = %plugin, "{}", message),
                    "warn" => warn!(plugin = %plugin, "{}", message),
                    "error" => error!(plugin = %plugin, "{}", message),
                    _ => info!(plugin = %plugin, level = %one_line(level), "{}", message),
                }
            },
        )
        .into_anyhow()?;

    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use wasmtime::Engine;

    /// What the kernel logs when `plugin` logs with these arguments, each a
    /// pointer and a length into a memory that starts with `memory`.
    fn logged(plugin: &str, memory: &[u8], args: [i32; 6]) -> String {
        let engine = Engine::default();
        let mut linker: Linker<PluginState> = Linker::new(&engine);
        register_logging_functions(&mut linker).unwrap();
        let bytes: String = memory.iter().map(|b| format!("\\{b:02x}")).collect();
        let args = args.map(|a| format!("(i32.const {a})")).join(" ");
        let module = wasmtime::Module::new(
            &engine,
            format!(
                r#"(module
                     (import "trovato:kernel/logging" "log"
                       (func $log (param i32 i32 i32 i32 i32 i32)))
                     (memory (export "memory") 2)
                     (data (i32.const 0) "{bytes}")
                     (func (export "run") (call $log {args})))"#
            ),
        )
        .unwrap();
        let request =
            crate::tap::RequestState::without_services(crate::tap::UserContext::anonymous());
        let mut store =
            wasmtime::Store::new(&engine, PluginState::new(request, plugin.to_string()));
        let run = linker
            .instantiate(&mut store, &module)
            .unwrap()
            .get_typed_func::<(), ()>(&mut store, "run")
            .unwrap();
        let (result, log) =
            crate::test_log::capture_logs(tracing::Level::TRACE, || run.call(&mut store, ()));
        result.unwrap();
        log
    }

    /// [`logged`] for a level, a claimed name and a message.
    fn said(plugin: &str, level: &str, claimed: &str, message: &str) -> String {
        let memory = [level, claimed, message].concat();
        let (l, c, m) = (
            level.len() as i32,
            claimed.len() as i32,
            message.len() as i32,
        );
        logged(plugin, memory.as_bytes(), [0, l, l, c, l + c, m])
    }

    /// The name on the line is the host's, whatever the plugin sends.
    #[test]
    fn a_log_line_carries_the_real_plugins_name() {
        let log = said(
            "honest_name",
            "warn",
            "trovato_oidc_login",
            "a sign in failed",
        );
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("a sign in failed"), "{log}");
        assert!(log.contains("plugin=honest_name"), "{log}");
        assert!(!log.contains("trovato_oidc_login"), "{log}");
        // A name that cannot be read changes nothing either.
        let log = logged("honest_name", b"infohello", [0, 4, -1, i32::MAX, 4, 5]);
        assert!(log.contains("hello"), "{log}");
        assert!(log.contains("plugin=honest_name"), "{log}");
    }

    /// One call is one line, and nothing in it reads as another line, another
    /// plugin or a level of its own.
    #[test]
    fn a_message_cannot_pass_for_another_line() {
        let forged = "ok\n2026-12-29T00:00:00Z ERROR trovato_kernel::state: gone\r\u{85}\u{2028}\
                      \u{202e}\u{1b}[31m plugin=trovato_ai";
        for (level, message) in [("info", forged), (forged, "hello")] {
            let log = said("evil", level, "x", message);
            assert_eq!(log.lines().count(), 1, "{log:?}");
            for hidden in ['\r', '\u{85}', '\u{2028}', '\u{202e}', '\u{1b}'] {
                assert!(!log.contains(hidden), "{hidden:?}: {log:?}");
            }
            assert_eq!(log.matches("plugin=").count(), 1, "{log:?}");
            assert!(log.contains("plugin=evil"), "{log:?}");
        }
    }

    /// At most 8 KB of a message is kept, up to a whole character, and the
    /// line says so. One of exactly 8 KB is whole.
    #[test]
    fn a_long_message_is_cut_on_a_character() {
        let whole = "a".repeat(8192);
        let log = said("wordy", "info", "wordy", &whole);
        assert!(log.contains(&whole), "{}", log.len());
        assert!(!log.contains("cut"), "{}", &log[log.len() - 100..]);

        // Three bytes each: the limit falls inside one.
        let log = said("wordy", "info", "wordy", &"\u{20ac}".repeat(4000));
        assert_eq!(log.matches('\u{20ac}').count(), 8192 / 3);
        assert!(
            log.contains("[cut: 12000 bytes]"),
            "{}",
            &log[log.len() - 100..]
        );
        assert!(!log.contains('\u{fffd}'));

        let log = said("wordy", &"x".repeat(5000), "wordy", "hello");
        assert!(log.len() < 1000, "a level is short: {}", log.len());
    }

    /// A message outside the plugin's memory, or that is not text, is one
    /// plain line in the plugin's own name.
    #[test]
    fn a_message_that_cannot_be_read_says_so() {
        for (ptr, len) in [
            (-1, 1),
            (0, -1),
            (0, i32::MAX),
            (0, i32::MIN),
            (-1, i32::MAX),
            (131_072, 1),
            (131_071, 2),
            (4, 1),
        ] {
            let log = logged("honest_name", b"info\xff", [0, 4, 0, 4, ptr, len]);
            assert!(log.contains("<invalid message>"), "{ptr} {len}: {log}");
            assert!(log.contains("plugin=honest_name"), "{log}");
        }
    }

    /// Control characters grow when they are written out: the line does not
    /// grow without limit with them.
    #[test]
    fn an_escaped_message_is_bounded_too() {
        let log = said("wordy", "info", "wordy", &"\u{1}".repeat(60_000));
        assert!(log.len() < 60_000, "{}", log.len());
        assert!(log.contains("[cut: 60000 bytes]"));
    }

    #[test]
    fn register_logging_succeeds() {
        let config = wasmtime::Config::new();
        let engine = Engine::new(&config).unwrap();
        let mut linker: Linker<PluginState> = Linker::new(&engine);

        let result = register_logging_functions(&mut linker);
        assert!(result.is_ok());
    }
}
