//! Portable interpreter images. The graph codec preserves object identity;
//! session roots and OS-backed resources are handled separately.

mod graph;
mod runtime;
mod session;
mod sources;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::value::{Argv, Value};
use super::{Flow, Interp};
use session::Image;

const MAGIC: &[u8] = b"REMACS-PDMP\0V1\n";
const HEADER: usize = MAGIC.len() + 32 + 32 + 8;
static EXECUTABLE: OnceLock<Result<[u8; 32], String>> = OnceLock::new();

#[derive(Clone)]
pub(crate) struct LoadedDump {
    pub file_name: super::text::EmacsText,
    pub load_time: f64,
}

#[derive(Debug)]
pub enum LoadError {
    Message(String),
    Exit(i128),
}
impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message),
            Self::Exit(code) => write!(f, "Startup exited with status {code}"),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Archive {
    version: u32,
    image: Image,
    track_referrers: bool,
    referrers: Option<Vec<Vec<u32>>>,
    #[serde(default)]
    preserve_doc_directory: bool,
}

fn executable_fingerprint() -> Result<[u8; 32], String> {
    EXECUTABLE
        .get_or_init(|| {
            let file = File::open(std::env::current_exe().map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
            file_fingerprint(std::io::BufReader::new(file), env!("REMACS_TARGET"))
                .map_err(|error| error.to_string())
        })
        .clone()
}

/// Return the hexadecimal executable identity used by portable images.
pub fn executable_fingerprint_hex() -> Result<String, String> {
    use std::fmt::Write;

    let digest = executable_fingerprint()?;
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut text, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(text)
}

pub(crate) fn install_fingerprint_variable(i: &mut Interp) {
    let id = i.q("pdumper-fingerprint");
    let value = executable_fingerprint_hex()
        .map(|text| Value::string_with_kind(text, false))
        .unwrap_or(Value::Nil);
    let symbol = i.obarray.symbol_mut(id);
    symbol.special = true;
    symbol.value = value;
    let documentation = i.q("variable-documentation");
    i.put_prop(
        id,
        documentation,
        Value::string("The fingerprint of this Emacs executable, as a hexadecimal string."),
    );
}

fn file_fingerprint(mut file: impl std::io::BufRead, target: &str) -> std::io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    // A Universal Mach-O contains distinct primitive registries and startup
    // values in one file. Thin executables retain their whole-file digest.
    if matches!(
        file.fill_buf()?,
        [0xca, 0xfe, 0xba, 0xbe | 0xbf, ..] | [0xbe | 0xbf, 0xba, 0xfe, 0xca, ..]
    ) {
        hasher.update(b"REmacs Mach-O slice\0");
        hasher.update(target.as_bytes());
    }
    let mut bytes = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hasher.update(&bytes[..n]);
    }
    Ok(hasher.finalize().into())
}

fn io_error<T: super::text::TextSource + ?Sized>(
    i: &mut Interp,
    label: &str,
    path: &T,
    error: std::io::Error,
) -> Flow {
    path.with_text(|path| {
        let name = match error.kind() {
            std::io::ErrorKind::NotFound => "file-missing",
            std::io::ErrorKind::PermissionDenied => "permission-denied",
            _ => "file-error",
        };
        let symbol = i.q(name);
        i.signal_data(
            symbol,
            vec![
                Value::string(label),
                Value::string(crate::editor::file_error_string(&error)),
                Value::string(path),
            ],
        )
    })
}

pub(crate) fn save(i: &mut Interp, args: Argv) -> super::EvalResult {
    if !i.noninteractive {
        return Err(i.error("Dumping Emacs currently works only in batch mode.  If you'd like it to work interactively, please consider contributing a patch to Emacs."));
    }
    if i.current_thread != 0 {
        return Err(i.error("This function can be called only in the main thread"));
    }
    if i.module_catch_depth != 0 || i.modules.has_global_refs() {
        return Err(i.error("Cannot dump an active dynamic module environment or global reference"));
    }
    if i.threads
        .iter()
        .filter(|thread| thread.borrow().alive)
        .count()
        > 1
    {
        return Err(i.error("No other Lisp threads can be running when this function is called"));
    }
    super::memory::collect_interp(i);
    let mark = i.specbind_depth();
    let processed = i.q("command-line-processed");
    if let Err(error) = i.specbind(processed, Value::Nil) {
        i.unbind_to(mark)?;
        return Err(error);
    }
    let result = (|| {
        let Value::Str(name) = &args[0] else {
            return Err(i.wrong_type_mut("stringp", &args[0]));
        };
        let name = name.borrow().clone();
        let path = crate::editor::expand_file_name_str(i, &name);
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o666);
        }
        let mut file = options
            .open(crate::editor::native_path(i, &path)?)
            .map_err(|e| io_error(i, "Opening dump output", &path, e))?;
        let image = Image::capture(i).map_err(|e| i.error(e))?;
        let track_referrers = args.get(1).is_some_and(Value::truthy);
        let referrers = track_referrers.then(|| {
            let mut reverse = vec![Vec::new(); image.nodes.len()];
            for (index, node) in image.nodes.iter().enumerate() {
                for target in node.references() {
                    reverse[target as usize].push(index as u32);
                }
            }
            reverse
        });
        let doc_directory = i.q("doc-directory");
        let preserve_doc_directory = !matches!(
            &i.obarray.symbol(doc_directory).value,
            Value::Str(directory) if *directory.borrow() == i.startup_doc_directory
        );
        let archive = Archive {
            version: 4,
            image,
            track_referrers,
            referrers,
            preserve_doc_directory,
        };
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        serde_json::to_writer(&mut compressor, &archive)
            .map_err(|e| i.error(format!("Cannot encode portable dump: {e}")))?;
        let body = compressor
            .finish()
            .map_err(|e| io_error(i, "Writing dump output", &path, e))?;
        let fingerprint = executable_fingerprint()
            .map_err(|e| i.error(format!("Cannot fingerprint executable: {e}")))?;
        let checksum: [u8; 32] = Sha256::digest(&body).into();
        let mut header = Vec::with_capacity(HEADER);
        header.extend_from_slice(MAGIC);
        header[0] = b'!';
        header.extend_from_slice(&fingerprint);
        header.extend_from_slice(&checksum);
        header.extend_from_slice(&(body.len() as u64).to_le_bytes());
        file.write_all(&header)
            .and_then(|_| file.write_all(&body))
            .and_then(|_| file.flush())
            .map_err(|e| io_error(i, "Writing dump output", &path, e))?;
        // A partially written file must never look like a complete image.
        file.seek(SeekFrom::Start(0))
            .and_then(|_| file.write_all(&MAGIC[..1]))
            .and_then(|_| file.flush())
            .map_err(|e| io_error(i, "Finishing dump output", &path, e))?;
        Ok(Value::Nil)
    })();
    i.unbind_to(mark)?;
    result
}

pub(crate) fn stats(i: &mut Interp, _args: Argv) -> super::EvalResult {
    let Some(info) = i.loaded_dump.clone() else {
        return Ok(Value::Nil);
    };
    Ok(Value::list(vec![
        Value::cons(Value::Sym(i.q("dumped-with-pdumper")), Value::t()),
        Value::cons(Value::Sym(i.q("load-time")), Value::float(info.load_time)),
        Value::cons(
            Value::Sym(i.q("dump-file-name")),
            Value::string(info.file_name),
        ),
    ]))
}

const STARTUP_VALUES: &[&str] = &[
    "command-line-args",
    "command-line-args-left",
    "command-line-processed",
    "default-directory",
    "process-environment",
    "initial-environment",
    "exec-path",
    "exec-directory",
    "shell-file-name",
    "invocation-name",
    "invocation-directory",
    "user-emacs-directory",
    "startup-init-directory",
    "startup--xdg-config-home-emacs",
    "native-comp-eln-load-path",
    "comp-deferred-pending-h",
    "startup--original-eln-load-path",
    "installation-directory",
    "data-directory",
    "doc-directory",
    "configure-info-directory",
    "ns-version-string",
    "charset-map-path",
    "noninteractive",
    "window-system",
    "initial-window-system",
    "before-init-time",
    "after-init-time",
    "standard-input",
    "standard-output",
    "load-file-name",
    "load-true-file-name",
    "load-in-progress",
    "current-load-list",
    "lexical-binding",
    "last-event-frame",
];

fn restore_startup_values(i: &mut Interp, values: Vec<(String, Value)>) {
    for (name, value) in values {
        let id = i.q(&name);
        i.obarray.symbol_mut(id).value = value;
    }
}

fn restore_initial_buffer_directories(i: &mut Interp) {
    let symbol = i.q("default-directory");
    let directory = i.obarray.symbol(symbol).value.clone();
    // GNU init_buffer refreshes these two buffers for the new process.
    // Other restored buffers can have their own working directories.
    for name in ["*scratch*", " *Minibuf-0*"] {
        if let Some(buffer) = i.buffers.by_name(name).and_then(|id| i.buffers.get(id)) {
            buffer.borrow_mut().locals.insert(symbol, directory.clone());
        }
    }
}

/// Restore a fresh interpreter. Images never mutate an already executing
/// Lisp stack, and no raw heap/function addresses are read from the file.
pub fn load(path: &Path) -> std::result::Result<Interp, LoadError> {
    load_with_arguments(path, None)
}

pub fn load_with_arguments(
    path: &Path,
    arguments: Option<&[String]>,
) -> std::result::Result<Interp, LoadError> {
    let start = Instant::now();
    let fail = |message: String| LoadError::Message(format!("{}: {message}", path.display()));
    let mut file = File::open(path).map_err(|e| fail(e.to_string()))?;
    let mut header = vec![0u8; HEADER];
    file.read_exact(&mut header)
        .map_err(|e| fail(format!("Incomplete portable dump: {e}")))?;
    if &header[..MAGIC.len()] != MAGIC {
        return Err(fail("Invalid portable dump format".into()));
    }
    let fingerprint = executable_fingerprint().map_err(&fail)?;
    if header[MAGIC.len()..MAGIC.len() + 32] != fingerprint {
        return Err(fail(
            "Portable dump belongs to another executable build".into(),
        ));
    }
    let length = u64::from_le_bytes(header[HEADER - 8..].try_into().unwrap());
    if length.checked_add(HEADER as u64)
        != Some(file.metadata().map_err(|e| fail(e.to_string()))?.len())
    {
        return Err(fail("Incorrect portable dump length".into()));
    }
    let mut body = Vec::new();
    file.read_to_end(&mut body)
        .map_err(|e| fail(e.to_string()))?;
    let checksum: [u8; 32] = Sha256::digest(&body).into();
    if header[MAGIC.len() + 32..MAGIC.len() + 64] != checksum {
        return Err(fail("Portable dump checksum mismatch".into()));
    }
    let decompressor = flate2::read::ZlibDecoder::new(body.as_slice());
    let mut archive: Archive = serde_json::from_reader(decompressor)
        .map_err(|e| fail(format!("Invalid portable dump data: {e}")))?;
    if archive.version != 4 {
        return Err(fail("Unsupported portable dump version".into()));
    }
    let mut i = Interp::new();
    let load_path = i.q("load-path");
    let fresh_path = i.symbol_value(load_path);
    archive.image.relocate_bundled_sources().map_err(&fail)?;
    let fresh: Vec<_> = STARTUP_VALUES
        .iter()
        // Stock resource paths follow the consumer executable. A saved
        // custom DOC directory belongs to the saved documentation offsets.
        .filter(|&&name| name != "doc-directory" || !archive.preserve_doc_directory)
        .filter_map(|name| {
            i.q_soft(name)
                .map(|id| ((*name).to_owned(), i.obarray.symbol(id).value.clone()))
        })
        .collect();
    let file_name = crate::editor::expand_file_name_str(
        &mut i,
        &super::text::EmacsText::from_os_str(path.as_os_str()),
    );
    i.reset_dump_execution();
    archive.image.restore(&mut i).map_err(&fail)?;
    let doc_directory = i.q("doc-directory");
    let relocate_docs = !archive.preserve_doc_directory
        && !matches!(&i.obarray.symbol(doc_directory).value,
            Value::Str(directory) if *directory.borrow() == i.startup_doc_directory);
    restore_startup_values(&mut i, fresh);
    if relocate_docs {
        super::builtins::misc::relocate_builtin_docs(&mut i);
    }
    restore_initial_buffer_directories(&mut i);
    if std::env::var_os("EMACSLOADPATH").is_some() {
        let id = i.q("load-path");
        i.obarray.symbol_mut(id).value = fresh_path;
    }
    i.loaded_dump = Some(LoadedDump {
        file_name,
        load_time: start.elapsed().as_secs_f64(),
    });
    if let Some(arguments) = arguments {
        i.set_startup_arguments(arguments);
    }
    match super::builtins::evalfn::call_hook(&mut i, "after-pdump-load-hook") {
        Ok(_) => {
            // GNU's command-line captures the startup directory after the
            // dump hook. Our front ends call command-line-1 directly.
            let default_directory = i.q("default-directory");
            let directory = i
                .buffers
                .by_name("*scratch*")
                .map(|buffer| i.symbol_value_in_buffer(default_directory, buffer))
                .unwrap_or_else(|| i.obarray.symbol(default_directory).value.clone());
            let command_line_directory = i.q("command-line-default-directory");
            i.obarray.symbol_mut(command_line_directory).value = directory;
            Ok(i)
        }
        Err(Flow::Exit(code)) => Err(LoadError::Exit(code)),
        Err(flow) => {
            let message = match flow {
                Flow::Signal(signal) => format!(
                    "{} {}",
                    i.prin1_to_string(&signal.symbol()),
                    i.prin1_to_string(&signal.data())
                ),
                other => format!("{other:?}"),
            };
            Err(fail(format!("after-pdump-load-hook: {message}")))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn universal_executable_fingerprints_distinguish_cpu_slices() {
        use sha2::{Digest, Sha256};
        for magic in [0xcafebabeu32, 0xcafebabf, 0xbebafeca, 0xbfbafeca] {
            let data = magic.to_be_bytes();
            let arm = super::file_fingerprint(data.as_slice(), "aarch64-apple-darwin").unwrap();
            let intel = super::file_fingerprint(data.as_slice(), "x86_64-apple-darwin").unwrap();
            assert_ne!(arm, intel);
        }
        let thin = b"thin executable";
        let plain: [u8; 32] = Sha256::digest(thin).into();
        assert_eq!(super::file_fingerprint(thin.as_slice(), "aarch64-apple-darwin").unwrap(), plain);
    }

    use super::*;

    #[test]
    fn dump_startup_value_restore_keeps_original_symbol_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = crate::lisp::obarray::Obarray::new();
        let original = interp.q("load-path");
        interp.obarray.symbol_mut(original).value = Value::Int(17);
        assert!(interp.obarray.unintern_symbol(original));
        let replacement = interp.intern("load-path");
        interp.obarray.symbol_mut(replacement).value = Value::Int(23);

        restore_startup_values(&mut interp, vec![("load-path".to_owned(), Value::Int(31))]);

        assert_ne!(original, replacement);
        assert!(matches!(interp.symbol_value(original), Value::Int(31)));
        assert!(matches!(interp.symbol_value(replacement), Value::Int(23)));
    }

    #[test]
    fn dump_io_errors_keep_their_original_condition_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = crate::lisp::obarray::Obarray::new();
        let condition = interp.q("permission-denied");
        assert!(interp.obarray.unintern_symbol(condition));
        let replacement = interp.intern("permission-denied");

        let flow = io_error(
            &mut interp,
            "Opening dump output",
            "/tmp/remacs-portable-dump",
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "qa denied"),
        );

        assert_ne!(condition, replacement);
        assert!(matches!(flow, Flow::Signal(ref signal) if signal.is_symbol(condition)));
    }

    #[test]
    fn dump_save_unwinds_failed_command_line_binding() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp.noninteractive = true;
                interp
                    .eval_str(
                        "(defun dump-save-watcher (_symbol _value operation _where)\
                           (if (eq operation 'let) (signal 'file-error '(\"bind\")) nil))\
                         (add-variable-watcher 'command-line-processed #'dump-save-watcher)",
                    )
                    .unwrap();

                let mark = interp.specbind_depth();
                let result = save(
                    &mut interp,
                    vec![Value::string("/private/tmp/remacs-dump-bind-must-not-write")].into(),
                );
                assert!(
                    matches!(result, Err(Flow::Signal(ref signal)) if signal.is_symbol(super::super::obarray::sym::FILE_ERROR)),
                    "unexpected dump-save result: {result:?}"
                );
                assert_eq!(interp.specbind_depth(), mark);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
