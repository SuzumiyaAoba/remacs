//! Real legacy terminal bytes must reach their Emacs bindings unchanged.
#![cfg(unix)]
#[allow(dead_code)]
#[path = "support/probe.rs"]
mod probe;
use std::process::Command;
use std::time::Duration;

fn terminal_probe(case: &str) -> String {
    let script = format!(
        "{}/tests/support/terminal_session.py",
        env!("CARGO_MANIFEST_DIR")
    );
    let report = probe::run_command(
        Command::new("python3").args([
            &script,
            "--binary",
            env!("CARGO_BIN_EXE_remacs"),
            "--case",
            case,
        ]),
        Duration::from_secs(150),
    )
    .expect("run owned PTY session");
    assert!(
        !report.timed_out && report.status.success(),
        "{}",
        report.tail
    );
    assert!(report.tail.contains("\"status\": 0"), "{}", report.tail);
    report.tail
}

fn terminal_case(case: &str, expected: &str) {
    let result = terminal_probe(case);
    assert!(result.contains("\"frame\": true"), "{result}");
    assert!(
        result.contains(&format!("\"saved\": \"{expected}\"")),
        "{result}"
    );
}

#[test]
fn legacy_control_bytes_reach_their_original_bindings() {
    terminal_case("controls", "3c32383e3c32393e3c33303e3c33313e");
}

#[test]
fn control_underscore_undoes_the_last_insertion() {
    terminal_case("undo", "616263");
}

#[test]
fn input_clears_the_previous_echo_message_and_runs_the_hook() {
    terminal_case("clear-echo-message", "286e696c203129");
}

#[test]
fn momentary_display_is_visible_and_preserves_the_next_editing_key() {
    terminal_case("momentary-display", "6261736558");
}

#[test]
fn timed_key_reads_clear_the_prompt_on_input_but_not_on_timeout() {
    terminal_case(
        "timed-read-event",
        "28313033206e696c206e696c202251412d54494d45442d454d5054593e2022206e696c29",
    );
}

#[test]
fn clear_message_function_can_preserve_the_echo_message() {
    terminal_case("preserve-echo-message", "282251412d5354414c452d4d45535341474522203229");
}

#[test]
fn set_message_function_changes_display_without_rewriting_the_log() {
    terminal_case(
        "set-message-function",
        concat!(
            "282251412d4f524947494e414c22202251412d444953504c4159454422",
            "2074206e696c202251412d46414c4c4241434b22206e696c20626f6c6420626f6c6429",
        ),
    );
}

#[test]
fn completed_key_sequences_increment_num_input_keys() {
    terminal_case("input-key-count", "783a333a34");
}

#[test]
fn nonmacro_input_counter_only_counts_events_outside_macro_playback() {
    terminal_case("nonmacro-event-count", "7861623a333a30");
}

#[test]
fn numeric_prefix_sequences_use_the_transient_keymap() {
    terminal_case(
        "numeric-prefix-sequences",
        "3c283136293e3c31323e3c2d333e3333333333333333333333333c6e696c3e",
    );
}

#[test]
fn pending_prefix_is_displayed_in_the_echo_area() {
    terminal_case("prefix-echo", "585858585858585858585858");
}

#[test]
fn control_h_after_a_prefix_describes_its_bindings() {
    terminal_case("prefix-help", "2822432d7820432d6822207429");
}

#[test]
fn echo_keystrokes_help_can_hide_only_the_hint() {
    terminal_case("prefix-echo-no-help", "585858585858585858585858");
}

#[test]
fn set_message_function_can_filter_key_echo_without_logging_it() {
    terminal_case("key-echo-display-function", "5858585858585858585858583a6e696c");
}

#[test]
fn zero_echo_keystrokes_disables_prefix_display() {
    terminal_case("prefix-echo-disabled", "585858585858585858585858");
}

#[test]
fn remapping_preserves_the_original_command_identity() {
    terminal_case(
        "command-remapping",
        "71612d6f726967696e616c2f71612d72656d61707065642f71612d72656d6170706564",
    );
}

#[test]
fn command_query_runs_only_after_confirmation() {
    terminal_case("command-query", "73686f72746c6f6e67");
}

#[test]
fn pre_command_hook_can_replace_the_command_and_prefix() {
    terminal_case(
        "pre-command-replacement",
        concat!(
            "71612d686f6f6b2d6f726967696e616c2f",
            "71612d686f6f6b2d7265706c6163656d656e742f",
            "71612d686f6f6b2d6f726967696e616c2f372f2837206e696c29"
        ),
    );
}

#[test]
fn double_escape_after_control_x_repeats_a_complex_command() {
    terminal_case("repeat-complex-command", "72657065617465647265706561746564");
}

#[test]
fn repeat_uses_the_last_command_and_its_prefix() {
    terminal_case("repeat-with-prefix", "7878787878787878");
}

#[test]
fn named_keyboard_macros_execute_with_a_prefix_and_can_be_recorded() {
    terminal_case("named-keyboard-macro", "7a7a7a783a74");
}

#[test]
fn changing_the_macro_index_seeks_forward_and_backward() {
    terminal_case("keyboard-macro-seek", "797a3a28312031203129");
}

#[test]
fn replacing_or_stopping_an_active_macro_preserves_the_callers_queue() {
    terminal_case("keyboard-macro-replacement", "61627a");
}

#[test]
fn editing_the_macro_array_updates_pending_events_at_each_depth() {
    terminal_case("keyboard-macro-aset", "7673");
}

#[test]
fn macro_termination_hook_runs_after_loop_exit_and_quit() {
    terminal_case("keyboard-macro-termination", "78783a28286e696c20302920286e696c20302929");
}

#[test]
fn a_physical_key_read_after_macro_events_uses_the_terminal_frame() {
    terminal_case("keyboard-macro-read-past-end", "28313033203131342074207429");
}

#[test]
fn commands_see_the_physical_frame_or_macro_as_the_input_source() {
    terminal_case("command-event-frame", "2874206d6163726f206d6163726f29");
}

#[test]
fn quitting_a_recording_preserves_the_last_completed_macro() {
    terminal_case("record-keyboard-macro", "6162636162635a3a5b39372039382039395d2f6e696c");
}

#[test]
fn commands_can_enable_recursive_minibuffer_argument_reading() {
    terminal_case("recursive-minibuffer", "696e6e65723a6f75746572");
}

#[test]
fn control_a_and_control_k_replace_minibuffer_input_without_touching_the_prompt() {
    terminal_case("minibuffer-replace-input", "616c706861");
}

#[test]
fn choosing_completion_returns_the_minibuffer_input_not_the_list() {
    terminal_case("minibuffer-completion-help", "616d626572");
}

#[test]
fn logical_line_motion_respects_field_boundaries() {
    terminal_case("line-motion-fields", "283720313120313520313529");
}

#[test]
fn password_minibuffer_masks_input_and_excludes_it_from_recordings() {
    terminal_case("password-input", "28742074207429");
}

#[test]
fn minibuffer_content_operations_respect_narrowing_and_text_properties() {
    terminal_case(
        "narrowed-minibuffer-contents",
        "28226564697461626c652220626f6c64206e696c206f6b202270726566697867756172642229",
    );
}

#[test]
fn read_from_minibuffer_preserves_properties_only_when_enabled() {
    terminal_case("read-minibuffer-properties", "28227365656422206e696c2022736565642220626f6c6429");
}

#[test]
fn substitute_in_file_name_respects_quoting_and_file_name_handlers() {
    terminal_case(
        "quoted-filename-substitution",
        concat!(
            "28222f3a2f746d702f2451415f5041544822",
            "20222f3a2f6c69746572616c2f2f2f2451415f5041544822",
            "2022737562737469747574652d696e2d66696c652d6e616d653a7669727475616c3a2451415f504154482229",
        ),
    );
}

#[test]
fn substitute_in_file_name_calls_the_lisp_environment_expander() {
    terminal_case(
        "filename-env-expander",
        concat!(
            "28222f72696768742f244b4545502220222f63686f73656e2f6c65616622",
            "202877726f6e672d747970652d617267756d656e7420737472696e67702034322929",
        ),
    );
}

#[test]
fn control_g_cancels_only_the_innermost_minibuffer() {
    terminal_case("recursive-minibuffer-quit", "6d697373696e673a6f75746572");
}

#[test]
fn startup_eval_continues_into_the_editor() {
    terminal_case("startup-eval", "73746172747570");
}

#[test]
fn startup_load_continues_into_the_editor() {
    terminal_case("startup-load", "73746172747570");
}

#[test]
fn startup_funcall_continues_into_the_editor() {
    terminal_case("startup-funcall", "0a");
}

#[cfg(target_os = "macos")]
#[test]
fn startup_preserves_a_three_column_three_row_terminal() {
    let result = terminal_probe("startup-narrow-tty");
    assert!(result.contains("\"state\": \"(3 3)\""), "{result}");
}

#[test]
fn bells_and_undefined_keys_stop_a_running_macro() {
    let result = terminal_probe("startup-ding-macro");
    assert!(result.contains(r#""state": "(user-error user-error \"RB\")""#), "{result}");
}

#[test]
fn extended_command_sets_command_identity_and_consumes_the_explicit_prefix() {
    let result = terminal_probe("startup-mx-prefix");
    assert!(
        result.contains(
            r#""state": "((((4) (4) nil t t t) (7 7 nil t t t) (nil nil nil t t t)) 99 t)""#
        ),
        "{result}"
    );
}
