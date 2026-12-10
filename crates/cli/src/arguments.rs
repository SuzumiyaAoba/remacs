//! Share option/operand boundaries across startup and command execution.

mod order;
pub(crate) use order::sort as sort_initial_arguments;

#[derive(Debug, PartialEq)]
pub enum Argument<'a> {
    Option { index: usize, name: &'a str },
    File(&'a str),
}

/// Recognize supported options, consuming their operands even when an
/// operand looks like an option or `--`.  Only a standalone separator
/// ends option processing; every subsequent argument is a file name.
pub fn arguments(args: &[String]) -> Arguments<'_> {
    Arguments {
        args,
        index: 0,
        options: true,
    }
}

pub struct Arguments<'a> {
    args: &'a [String],
    index: usize,
    options: bool,
}

/// An execution view of a spelling; the original argv token is retained.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OptionForm<'a> {
    pub name: &'static str,
    pub value: Option<&'a str>,
}

/// Normalize supported GNU aliases and double-hyphen inline values. Do not
/// call this on operands or filenames after the standalone separator.
pub fn normalize_option(raw: &str) -> Option<OptionForm<'_>> {
    let (spelling, value) = if raw.starts_with("--") {
        match raw.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (raw, None),
        }
    } else {
        (raw, None)
    };
    let spelling = order::startup_long_name(spelling).unwrap_or(spelling);
    let name = match spelling {
        "--eval" | "-eval" => "--eval",
        "--execute" | "-execute" => "--execute",
        "--load" | "-load" => "--load",
        "-l" => "-l",
        "--funcall" | "-funcall" => "--funcall",
        "-f" => "-f",
        "--directory" | "-directory" => "--directory",
        "--init-directory" | "-init-directory" => "--init-directory",
        "-L" => "-L",
        "--script" | "-script" => "--script",
        "-chdir" => "--chdir",
        name if name.len() >= "--ch".len() && "--chdir".starts_with(name) => "--chdir",
        "-dump-file" => "--dump-file",
        name if name.len() >= "--dump".len() && "--dump-file".starts_with(name) => "--dump-file",
        "-module-assertions" => "--module-assertions",
        "-no-comp-spawn" => "--no-comp-spawn",
        name if name.len() >= "--no-c".len() && "--no-comp-spawn".starts_with(name) => {
            "--no-comp-spawn"
        }
        name if name.len() >= "--module-assert".len()
            && "--module-assertions".starts_with(name) =>
        {
            "--module-assertions"
        }
        "--ieval" => "--ieval",
        "--batch" | "-batch" => "--batch",
        "--terminal" | "-t" => "--terminal",
        "-daemon" | "-bg-daemon" | "--bg-daemon" | "--bg-daemo" | "--daemon" | "--daemo"
        | "--daem" | "--dae" => "--bg-daemon",
        "-fg-daemon" | "--fg-daemon" | "--fg-daemo" => "--fg-daemon",
        "-Q" => "-Q",
        "--quick" | "-quick" => "--quick",
        "-q" => "-q",
        "--no-init" | "--no-init-file" | "-no-init-file" => "--no-init",
        "--no-site-file" | "-no-site-file" => "--no-site-file",
        "--no-site-lisp" | "-nsl" => "--no-site-lisp",
        "--no-build-details" | "-no-build-details" => "--no-build-details",
        "--no-x-resources" | "-no-x-resources" => "--no-x-resources",
        "--debug-init" | "-debug-init" => "--debug-init",
        "-D" | "--basic-display" | "-basic-display" => "--basic-display",
        "-nbc" | "--no-blinking-cursor" | "-no-blinking-cursor" => "--no-blinking-cursor",
        "-nw" | "--no-window-system" | "--no-windows" => "-nw",
        "--version" | "-version" => "--version",
        "--fingerprint" | "-fingerprint" => "--fingerprint",
        "--help" | "-help" => "--help",
        _ => return None,
    };
    if value.is_some()
        && !matches!(
            name,
            "--eval"
                | "--execute"
                | "--load"
                | "--funcall"
                | "--directory"
                | "--chdir"
                | "--terminal"
                | "--init-directory"
                | "--dump-file"
                | "--bg-daemon"
                | "--fg-daemon"
        )
    {
        return None;
    }
    Some(OptionForm { name, value })
}

/// GNU changes directory before loading a portable image or initializing Lisp.
pub(crate) fn take_working_directory(args: &mut Vec<String>) -> Option<String> {
    take_startup_operand(args, "--chdir")
}

pub(crate) fn take_terminal(args: &mut Vec<String>) -> Option<String> {
    take_startup_operand(args, "--terminal")
}

fn take_startup_operand(args: &mut Vec<String>, name: &str) -> Option<String> {
    let (index, count, operand) = arguments(args).find_map(|argument| {
        let Argument::Option { index, name: spelling } = argument else {
            return None;
        };
        let option = normalize_option(spelling)?;
        if option.name != name {
            return None;
        }
        match option.value {
            Some(value) => Some((index, 1, value.to_owned())),
            None => Some((index, 2, args.get(index + 1)?.clone())),
        }
    })?;
    args.drain(index..index + count);
    Some(operand)
}

/// Whether the initial option consumes a separate argv element.
pub fn takes_operand(name: &str) -> bool {
    order::shape(name).is_some_and(|shape| shape.takes_operand)
}

impl<'a> Iterator for Arguments<'a> {
    type Item = Argument<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let current = self.index;
            let name = self.args.get(self.index)?.as_str();
            self.index += 1;
            if !self.options {
                return Some(Argument::File(name));
            }
            if name == "--" {
                self.options = false;
                continue;
            }
            let shape = order::shape(name);
            if shape.is_none() && normalize_option(name).is_none() {
                return Some(Argument::File(name));
            }
            if shape.is_some_and(|shape| shape.takes_operand) {
                self.index += usize::from(self.index < self.args.len());
            }
            return Some(Argument::Option {
                index: current,
                name,
            });
        }
    }
}

pub fn options(args: &[String]) -> impl Iterator<Item = &str> {
    arguments(args).filter_map(|arg| match arg {
        Argument::Option { name, .. } => normalize_option(name).map(|option| option.name),
        Argument::File(_) => None,
    })
}

/// Initial mode selection uses the same operand boundaries as execution.
#[derive(Default)]
pub(crate) struct StartupOptions {
    pub batch: bool,
    pub headless: bool,
    pub version: bool,
    pub fingerprint: bool,
    pub help: bool,
    pub module_assertions: bool,
    pub daemon: Option<DaemonOption>,
}

pub(crate) struct DaemonOption {
    pub background: bool,
    pub name: Option<String>,
}

impl StartupOptions {
    pub(crate) fn scan(args: &[String]) -> Self {
        let mut startup = Self::default();
        for argument in arguments(args) {
            let Argument::Option { name, .. } = argument else {
                continue;
            };
            let Some(option) = normalize_option(name) else {
                continue;
            };
            match option.name {
                "--batch" | "--script" => startup.batch = true,
                "--version" => startup.version = true,
                "--fingerprint" => startup.fingerprint = true,
                "--help" => startup.help = true,
                "--module-assertions" => startup.module_assertions = true,
                "--ieval" | "-nw" | "--terminal" => startup.headless = true,
                "--bg-daemon" | "--fg-daemon" if startup.daemon.is_none() => {
                    startup.daemon = Some(DaemonOption {
                        background: option.name == "--bg-daemon",
                        name: option.value.map(str::to_owned),
                    });
                }
                _ => {}
            }
        }
        startup.headless |= startup.batch || startup.version || startup.fingerprint || startup.help;
        startup
    }
}

/// Consume image and module-diagnostic options before Lisp command-line actions.
/// Operands and filenames following `--' retain their ordinary meaning.
pub fn dump_file(args: &[String]) -> Result<(Vec<String>, Option<String>), String> {
    let mut removed = std::collections::HashSet::new();
    let mut image = None;
    for argument in arguments(args) {
        if let Argument::Option { index, name } = argument {
            let Some(option) = normalize_option(name) else {
                continue;
            };
            if option.name == "--module-assertions" {
                removed.insert(index);
            }
            if option.name == "--dump-file" {
                let value = option
                    .value
                    .or_else(|| args.get(index + 1).map(String::as_str))
                    .ok_or("Option --dump-file requires an argument")?;
                image = Some(value.to_owned());
                removed.insert(index);
                if option.value.is_none() {
                    removed.insert(index + 1);
                }
            }
        }
    }
    Ok((
        args.iter()
            .enumerate()
            .filter(|(index, _)| !removed.contains(index))
            .map(|(_, arg)| arg.clone())
            .collect(),
        image,
    ))
}

/// Startup switches already handled when Lisp starts processing actions.
/// Preserve original action spellings, operands, and filenames after `--`.
pub(crate) fn lisp_arguments(args: &[String]) -> Vec<String> {
    let mut visible: Vec<_> = args.iter().map(|arg| Some(arg.as_str())).collect();
    for argument in arguments(args) {
        if let Argument::Option { index, name } = argument {
            let Some(option) = normalize_option(name) else {
                continue;
            };
            match option.name {
                // Site Lisp directories are absent from the default load path,
                // and the runtime already omits build time and build system.
                "--no-site-lisp" | "--no-build-details" => visible[index] = None,
                "-Q"
                | "--quick"
                | "-q"
                | "--no-init"
                | "--no-site-file"
                | "--no-x-resources"
                | "--debug-init"
                | "--basic-display"
                | "--no-blinking-cursor"
                | "--batch"
                | "-nw"
                | "--module-assertions" => visible[index] = None,
                "--no-comp-spawn" => visible[index] = None,
                "--init-directory" | "--dump-file" => {
                    visible[index] = None;
                    if option.value.is_none() && index + 1 < visible.len() {
                        visible[index + 1] = None;
                    }
                }
                "--script" => visible[index] = Some("-scriptload"),
                _ => {}
            }
        }
    }
    visible.into_iter().flatten().map(str::to_owned).collect()
}

/// Daemon startup runs normal-top-level, so GNU's Lisp still processes
/// initialization switches such as -Q and --init-directory.
pub(crate) fn daemon_arguments(args: &[String]) -> Vec<String> {
    let mut visible = args.iter().map(|arg| Some(arg.as_str())).collect::<Vec<_>>();
    let mut daemon_consumed = false;
    for argument in arguments(args) {
        if let Argument::Option { index, name } = argument {
            match normalize_option(name).map(|form| form.name) {
                Some("--bg-daemon" | "--fg-daemon") if !daemon_consumed => {
                    daemon_consumed = true;
                    visible[index] = None;
                }
                Some("--batch" | "-nw" | "--no-comp-spawn") => visible[index] = None,
                Some("--script") => visible[index] = Some("-scriptload"),
                Some("--no-init") => visible[index] = Some("-q"),
                _ => {}
            }
        }
    }
    visible.into_iter().flatten().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fingerprint_option_respects_operands_and_the_file_separator() {
        for flag in ["-fingerprint", "--fingerprint", "--fing"] {
            let options = StartupOptions::scan(&strings(&[flag]));
            assert!(options.fingerprint && options.headless);
            assert!(!StartupOptions::scan(&strings(&["--eval", flag, "--", flag])).fingerprint);
        }
        assert!(!StartupOptions::scan(&strings(&["--fi"])).fingerprint);
    }

    #[test]
    fn explicit_terminal_is_a_startup_operand() {
        let mut args = strings(&[
            "--eval", "-t", "--term=/dev/tty1", "-t", "/dev/tty2", "--", "--terminal",
        ]);
        assert!(StartupOptions::scan(&args).headless);
        assert_eq!(take_terminal(&mut args).as_deref(), Some("/dev/tty1"));
        assert_eq!(take_terminal(&mut args).as_deref(), Some("/dev/tty2"));
        assert_eq!(take_terminal(&mut args), None);
        assert_eq!(args, strings(&["--eval", "-t", "--", "--terminal"]));
        assert!(!StartupOptions::scan(&args).headless);
    }

    #[test]
    fn abbreviated_startup_options_use_the_sorted_argument_boundaries() {
        for flag in ["--bat", "--batc", "--scr", "--hel", "--vers", "--no-window-s"] {
            let args = strings(&["--eval", flag, "--", flag]);
            let options = StartupOptions::scan(&args);
            assert!(!options.headless, "{flag} is an operand or filename");
        }

        let batch = strings(&["--bat", "--eval", "noninteractive"]);
        assert!(StartupOptions::scan(&batch).batch);
        assert_eq!(lisp_arguments(&batch), strings(&["--eval", "noninteractive"]));
        let script = strings(&["--scr", "script.el"]);
        assert!(StartupOptions::scan(&script).batch);
        assert_eq!(lisp_arguments(&script), strings(&["-scriptload", "script.el"]));
        assert!(StartupOptions::scan(&strings(&["--hel"])).help);
        assert!(StartupOptions::scan(&strings(&["--vers"])).version);
        assert!(!StartupOptions::scan(&strings(&["--ver"])).version);
        assert!(StartupOptions::scan(&strings(&["--no-window-s"])).headless);
        assert!(!StartupOptions::scan(&strings(&["--ba"])).batch);
    }

    #[test]
    fn module_assertions_are_consumed_only_as_startup_options() {
        for flag in [
            "--module-assertions",
            "-module-assertions",
            "--module-assert",
        ] {
            let args = strings(&["-Q", "--batch", "-L", flag, flag, "--eval=nil", "--", flag]);
            assert!(StartupOptions::scan(&args).module_assertions);
            let (actions, image) = dump_file(&args).unwrap();
            assert!(image.is_none());
            assert_eq!(
                actions,
                strings(&["-Q", "--batch", "-L", flag, "--eval=nil", "--", flag])
            );
            assert_eq!(
                lisp_arguments(&actions),
                strings(&["-L", flag, "--eval=nil", "--", flag])
            );
        }
        for args in [
            strings(&["--init-directory", "--module-assertions"]),
            strings(&["--load", "--module-assertions", "--", "--module-assertions"]),
            strings(&[
                "--visit",
                "--module-assertions",
                "--insert",
                "--module-assertions",
            ]),
            strings(&["--module-asser", "-module-assert", "--module-assertions=x"]),
        ] {
            assert!(!StartupOptions::scan(&args).module_assertions);
        }
    }

    #[test]
    fn initial_sort_preserves_action_groups_and_the_literal_tail() {
        let args = strings(&[
            "first",
            "--kill",
            "-eval",
            "1",
            "--module-assertions=x",
            "-Q",
            "--batch",
            "--visit",
            "--module-assertions",
            "--batch",
            "--",
            "--version",
            "-Q",
        ]);
        assert_eq!(
            sort_initial_arguments(&args).unwrap(),
            strings(&[
                "--batch",
                "--module-assertions=x",
                "-Q",
                "first",
                "-eval",
                "1",
                "--visit",
                "--module-assertions",
                "--kill",
                "--",
                "--version",
                "-Q",
            ])
        );
        assert_eq!(
            sort_initial_arguments(&strings(&["--version", "--eval"])).unwrap_err(),
            "Option '--eval' requires an argument"
        );
    }

    #[test]
    fn startup_modes_share_aliases_and_respect_operands_and_separator() {
        for flag in ["--batch", "-batch", "--script", "-script"] {
            let mode = StartupOptions::scan(&strings(&[flag, "file"]));
            assert!(mode.batch && mode.headless, "{flag}");
            for args in [vec!["--load", flag], vec!["--", flag]] {
                let mode = StartupOptions::scan(&strings(&args));
                assert!(!mode.batch && !mode.headless, "{args:?}");
            }
        }
        for flag in ["--ieval", "-nw", "--no-window-system", "--help", "-version"] {
            let mode = StartupOptions::scan(&strings(&[flag]));
            assert!(mode.headless && !mode.batch, "{flag}");
        }
        for flag in ["-Q", "-q", "--quick", "--no-init-file", "--no-x-resources"] {
            assert!(!StartupOptions::scan(&strings(&[flag])).headless, "{flag}");
        }
    }

    #[test]
    fn daemon_options_set_the_mode_without_consuming_separate_operands() {
        for flag in ["--daemon=名前", "--bg-daemon=名前", "--dae=名前"] {
            let mode = StartupOptions::scan(&strings(&[flag]));
            assert!(!mode.headless && !mode.batch);
            let daemon = mode.daemon.unwrap();
            assert!(daemon.background);
            assert_eq!(daemon.name.as_deref(), Some("名前"));
        }
        let args = strings(&[
            "--fg-daemon", "visit-me", "-Q", "--init-directory", "sandbox",
            "-l", "--daemon=operand", "--", "--bg-daemon=filename",
        ]);
        let mode = StartupOptions::scan(&args).daemon.unwrap();
        assert!(!mode.background && mode.name.is_none());
        assert_eq!(daemon_arguments(&args), args[1..]);
        assert!(StartupOptions::scan(&strings(&[
            "--eval", "--fg-daemon", "--", "--bg-daemon",
        ])).daemon.is_none());
    }

    #[test]
    fn separator_preserves_every_remaining_filename() {
        let args = strings(&["-Q", "first", "--", "--eval", "(princ 123)", "--", "-Q"]);
        assert_eq!(
            arguments(&args).collect::<Vec<_>>(),
            vec![
                Argument::Option {
                    index: 0,
                    name: "-Q"
                },
                Argument::File("first"),
                Argument::File("--eval"),
                Argument::File("(princ 123)"),
                Argument::File("--"),
                Argument::File("-Q"),
            ]
        );
        assert_eq!(options(&args).collect::<Vec<_>>(), vec!["-Q"]);
    }

    #[test]
    fn option_operands_do_not_change_startup_or_end_options() {
        for option in [
            "--eval",
            "--execute",
            "--load",
            "-l",
            "--script",
            "--ieval",
            "-L",
            "--directory",
            "--init-directory",
            "-f",
            "--funcall",
            "--dump-file",
        ] {
            for operand in [
                "--",
                "--batch",
                "--script",
                "--version",
                "--help",
                "-help",
                "-nw",
                "--eval",
            ] {
                let args = strings(&[option, operand, "file", "--batch", "--", "--version"]);
                assert_eq!(
                    options(&args).collect::<Vec<_>>(),
                    vec![option, "--batch"],
                    "{option} {operand}"
                );
                assert_eq!(arguments(&args).last(), Some(Argument::File("--version")));
            }
        }
    }

    #[test]
    fn inline_directory_is_an_option_but_not_an_operand_pair() {
        let args = strings(&["--directory=--eval", "file"]);
        assert_eq!(options(&args).collect::<Vec<_>>(), vec!["--directory"]);
        assert_eq!(arguments(&args).last(), Some(Argument::File("file")));
    }

    #[test]
    fn init_directory_inline_and_aliases_keep_operand_boundaries() {
        let args = strings(&["--init-directory=--batch", "file"]);
        assert_eq!(options(&args).collect::<Vec<_>>(), vec!["--init-directory"]);
        assert!(!StartupOptions::scan(&args).headless);
        let args = strings(&["-init-directory", "--batch", "file"]);
        assert_eq!(options(&args).collect::<Vec<_>>(), vec!["--init-directory"]);
        assert!(!StartupOptions::scan(&args).headless);
    }

    #[test]
    fn aliases_and_inline_values_share_the_execution_view() {
        for (raw, canonical) in [
            ("-eval", "--eval"),
            ("-execute", "--execute"),
            ("-load", "--load"),
            ("-funcall", "--funcall"),
            ("-directory", "--directory"),
            ("-script", "--script"),
            ("-quick", "--quick"),
            ("-version", "--version"),
            ("-no-init-file", "--no-init"),
            ("--no-init-file", "--no-init"),
            ("-batch", "--batch"),
        ] {
            let form = normalize_option(raw).unwrap();
            assert_eq!(form.name, canonical);
            assert_eq!(form.value, None);
            let args = strings(&[raw, "--"]);
            assert_eq!(options(&args).next(), Some(canonical));
        }
        for raw in ["--eval=(princ \"a=b\")", "--execute=(princ \"a=b\")"] {
            assert_eq!(
                normalize_option(raw).unwrap().value,
                Some("(princ \"a=b\")")
            );
            assert!(!takes_operand(raw));
        }
        assert_eq!(normalize_option("--eval=").unwrap().value, Some(""));
        for raw in [
            "-eval=(princ 7)",
            "-execute=x",
            "-LA",
            "-no-window-system",
            "--quick=x",
        ] {
            assert!(normalize_option(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn canonical_startup_scan_keeps_raw_tokens_and_operand_boundaries() {
        let args = strings(&[
            "-load",
            "--eval=(princ 7)",
            "-eval",
            "--",
            "--directory=--batch",
            "--",
            "-version",
        ]);
        assert_eq!(
            options(&args).collect::<Vec<_>>(),
            vec!["--load", "--eval", "--directory"]
        );
        assert_eq!(arguments(&args).last(), Some(Argument::File("-version")));
        assert_eq!(args[0], "-load");
        assert_eq!(args[1], "--eval=(princ 7)");
    }

    #[test]
    fn help_is_a_startup_flag_only_outside_operands_and_separator() {
        for spelling in ["--help", "-help"] {
            assert_eq!(normalize_option(spelling).unwrap().name, "--help");
            assert!(!takes_operand(spelling));
            assert_eq!(
                options(&strings(&[spelling])).collect::<Vec<_>>(),
                vec!["--help"]
            );
            assert_eq!(options(&strings(&["--", spelling])).count(), 0);
            assert_eq!(
                options(&strings(&["--load", spelling])).collect::<Vec<_>>(),
                vec!["--load"]
            );
        }
        assert!(normalize_option("-h").is_none());
        assert!(normalize_option("--help=value").is_none());
    }

    #[test]
    fn mixed_repeated_options_and_files_keep_original_indices() {
        let args = strings(&[
            "a", "--eval", "one", "b", "-l", "--", "--eval", "two", "--", "-l", "c",
        ]);
        assert_eq!(
            arguments(&args).collect::<Vec<_>>(),
            vec![
                Argument::File("a"),
                Argument::Option {
                    index: 1,
                    name: "--eval"
                },
                Argument::File("b"),
                Argument::Option {
                    index: 4,
                    name: "-l"
                },
                Argument::Option {
                    index: 6,
                    name: "--eval"
                },
                Argument::File("-l"),
                Argument::File("c"),
            ]
        );
    }

    #[test]
    fn empty_trailing_separator_and_missing_operand_are_safe() {
        assert_eq!(arguments(&[]).count(), 0);
        assert_eq!(arguments(&strings(&["--"])).count(), 0);
        let args = strings(&["--batch", "--"]);
        assert_eq!(options(&args).collect::<Vec<_>>(), vec!["--batch"]);
        let args = strings(&["--eval"]);
        assert_eq!(options(&args).collect::<Vec<_>>(), vec!["--eval"]);
    }

    #[test]
    fn dump_options_are_initial_options_with_ordinary_operand_boundaries() {
        let args = strings(&[
            "--dump-file",
            "first",
            "--eval",
            "--dump-file=operand",
            "--dump-file=second",
            "--",
            "--dump-file",
            "literal",
        ]);
        assert_eq!(
            dump_file(&args).unwrap(),
            (
                strings(&[
                    "--eval",
                    "--dump-file=operand",
                    "--",
                    "--dump-file",
                    "literal"
                ]),
                Some("second".into())
            )
        );
        let args = strings(&["--dump-file", "--batch", "--eval", "x"]);
        assert_eq!(
            options(&args).collect::<Vec<_>>(),
            vec!["--dump-file", "--eval"]
        );
        assert_eq!(
            dump_file(&args).unwrap(),
            (strings(&["--eval", "x"]), Some("--batch".into()))
        );
        assert!(dump_file(&strings(&["--dump-file"])).is_err());
    }
}
