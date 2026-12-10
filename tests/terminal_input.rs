//! Real legacy terminal bytes must reach their Emacs bindings unchanged.
#![cfg(unix)]
#[allow(dead_code)]
#[path = "support/probe.rs"]
mod probe;
use std::process::Command;
use std::time::Duration;

fn terminal_probe(case: &str) -> String {
    terminal_probe_status(case, 0)
}

fn terminal_probe_status(case: &str, exit_status: i32) -> String {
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
    assert!(report.tail.contains(&format!("\"status\": {exit_status},")), "{}", report.tail);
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
fn terminal_replays_bracketed_paste_from_a_keyboard_macro() {
    terminal_case(
        "bracketed-paste-macro",
        "e697a5e69cace8aa9e096c696e650a0a7365636f6e640ae697a5e69cace8aa9e096c696e650a0a7365636f6e640a726177",
    );
}

#[test]
fn terminal_replays_isearch_paste_from_a_keyboard_macro() {
    terminal_case(
        "isearch-paste-macro",
        "28282831312022e697a5e69cace8aa9e2229202831312022e697a5e69cace8aa9e222929205b313920323720393120353020343820343820313236203233302031353120313635203233302031353620313732203233322031373020313538203237203931203530203438203439203132362031335d29",
    );
}

#[test]
fn terminal_isearch_paste_macro_honors_the_search_keymap() {
    terminal_case(
        "isearch-paste-binding",
        "28282831372022616674657222292028313720226166746572222929205b313920323720393120353020343820343820313236203233302031353120313635203233302031353620313732203233322031373020313538203237203931203530203438203439203132362031335d290a2828787465726d2d70617374652022e697a5e69cace8aa9e22292022616674657222290a2828787465726d2d70617374652022e697a5e69cace8aa9e22292022616674657222290a",
    );
}

#[test]
fn terminal_coordinates_follow_truncation_in_split_windows() {
    terminal_case(
        "truncated-split-coordinates",
        "2828283020302920283334203029202833382030292028333820302920283020312920283235203129202833382036292028302032312929202828302030292028333420302920283334203029202833342030292028302031292028323520312920283334203629202830203231292929",
    );
}

#[test]
fn terminal_last_display_row_coordinates_include_horizontal_scroll() {
    terminal_case(
        "hscroll-split-coordinates",
        "2828282d3820302920283236203029202833302030292028333820302920282d38203129202831372031292028333820362920282d3820323129292028282d313220302920283232203029202832362030292028333420302920282d3132203129202831332031292028333420362920282d3132203231292929",
    );
}

#[test]
fn terminal_truncated_buffer_end_coordinates_follow_the_empty_row() {
    terminal_case(
        "hscroll-end-coordinates",
        "2828282d3820302920283232203129202832362031292028333820312920283338203129206e696c206e696c20282d38203229292028282d313220302920283138203129202832322031292028333420312920283334203129206e696c206e696c20282d31322032292929",
    );
}

#[test]
fn terminal_right_margin_uses_the_truncation_marker_position() {
    terminal_case(
        "hscroll-right-margin",
        "28283132312072696768742d6d617267696e29202828313231206e696c2920283132312072696768742d6d617267696e2920283132312072696768742d6d617267696e292929",
    );
}

#[test]
fn terminal_numbered_window_clicks_respect_the_gutter() {
    terminal_case(
        "numbered-split-hit",
        "28283837206c6566742d6d617267696e202830202e203129202830202e2030292920283837206e696c202830202e203129202830202e2030292920283838206e696c202831202e20312920282d34202e2030292920283838206e696c202833202e20312920282d32202e2030292920283838206e696c202835202e203129202830202e2030292920283932206e696c202839202e203129202830202e203029292028313137206e696c20283334202e203129202830202e2030292920283131372072696768742d6d617267696e20283338202e203129202830202e2030292920283131372072696768742d6d617267696e20283339202e203129202831202e2030292929",
    );
}

#[test]
fn terminal_numbered_wrap_accounts_for_line_number_offset() {
    terminal_case("numbered-offset-wrap", "28283420302920283420302929");
}

#[test]
fn terminal_numbered_wrap_adjusts_at_a_line_number_digit_boundary() {
    terminal_case("numbered-offset-crossing", "282834203029202834203629203531392036363729");
}

#[test]
fn terminal_vertical_motion_retains_its_column_across_number_gutter_widths() {
    terminal_case(
        "numbered-offset-motion",
        "28283634392035362920283636362037332920283639322032352920283732312035342920283734302037332920283736362032352920283739352035342920283736362032352920283734302037332920283732312035342920283639322032352920283636362037332920283634392035362929",
    );
}

#[test]
fn terminal_accepts_utf8_split_across_reads_with_and_without_meta() {
    terminal_case("split-terminal-utf8", "28742022e697a52229");
}

#[test]
fn terminal_input_method_leaves_following_events_after_minibuffer_exit() {
    terminal_case("terminal-input-method-minibuffer-exit", "2822222031323029");
}

#[test]
fn terminal_input_method_makes_following_events_available_to_the_first_command() {
    terminal_case("terminal-input-method-following", "28393920222229");
}

#[test]
fn terminal_command_input_honors_a_buffer_local_input_method_function() {
    terminal_case(
        "terminal-command-input-method",
        "c3a9e697a5e8aa9e7c282251412d4245464f52452d494e5055542d4d4554484f4422206e696c205b5d29",
    );
}

#[test]
fn terminal_quoted_insert_accepts_octal_unicode_and_control_characters() {
    terminal_case(
        "quoted-terminal-input",
        "282839372032333320372920323630383520393820393920282251412d4d4554484f443e22206e696c205b5d29205b33203131345d205b3130315d20313032205b332039375d29",
    );
}

#[test]
fn terminal_inherited_read_event_preserves_paste_delimiters_and_escape_keys() {
    terminal_case(
        "inherited-paste-after-sit-for",
        "286e696c20323720393120353020343820343820313236203236303835203237203931203530203438203439203132362032372031323029",
    );
}

#[test]
fn terminal_sit_for_leaves_paste_bytes_available_for_raw_reading() {
    terminal_case(
        "raw-paste-after-sit-for",
        "286e696c20323720393120353020343820343820313236203131322039372031313520313136203130312032372039312035302034382034392031323629",
    );
}

#[test]
fn terminal_raw_input_preserves_bytes_without_changing_key_sequences() {
    terminal_case("raw-terminal-input", "2832333020283135312031363529205b32363038355d2022e697a52229");
}

#[test]
fn terminal_preserves_malformed_utf8_as_separate_byte_events() {
    terminal_case("invalid-terminal-utf8", "2832353520313935203430203139322036352032323620313330203333206e696c29");
}

#[test]
fn terminal_completes_and_saves_a_unicode_file_name_containing_a_dollar() {
    terminal_case(
        "unicode-file-completion",
        "2822636166c3a92d24e8b387e696992e747874222022e58583e381aee58685e5aeb90ae29c930a2229",
    );
}

#[cfg(target_os = "macos")]
#[test]
fn terminal_hangup_autosaves_and_runs_shutdown_hooks() {
    let report = terminal_probe_status("terminal-hangup", 1);
    assert!(report.contains("\"saved\": \"686f6f6b7c64726166746f726967696e616c7c6f726967696e616c\""), "{report}");
}

#[cfg(target_os = "macos")]
#[test]
fn terminal_termination_autosaves_and_runs_shutdown_hooks() {
    let report = terminal_probe_status("terminal-termination", 15);
    assert!(report.contains("\"saved\": \"686f6f6b7c64726166746f726967696e616c7c6f726967696e616c\""), "{report}");
}

#[test]
fn terminal_recovers_a_saved_session_with_keyboard_confirmation() {
    terminal_case("recover-session", "6f726967696e616c0a64726166740a");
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
fn terminal_vertical_motion_skips_hidden_lines() {
    terminal_case("elisp-hidden-motion", "28323532203120666f6e742d6c6f636b2d6b6579776f72642d6661636529");
}

#[test]
fn terminal_page_scroll_skips_hidden_lines() {
    terminal_case("elisp-hidden-page", "28323731203237312032373120323532203229");
}

#[test]
fn terminal_page_scroll_from_a_hidden_window_start() {
    terminal_case("elisp-hidden-page-repeat", "283237322032373220323732203237322032373229");
}

#[test]
fn terminal_recenter_skips_hidden_lines() {
    terminal_case("elisp-hidden-recenter", "2832373120323731203235342031203129");
}

#[test]
fn terminal_page_scroll_preserves_visible_row_over_hidden_lines() {
    terminal_case("elisp-hidden-page-preserve", "283237342032373120323734203237312032373129");
}

#[test]
fn terminal_auto_scroll_skips_hidden_lines_near_top_margin() {
    terminal_case("elisp-hidden-auto-scroll", "2832373120323731203235342031203129");
}

#[test]
fn terminal_displays_fontifies_and_locates_lisp_after_hidden_lines() {
    terminal_case(
        "elisp-hidden-lines",
        "28666f6e742d6c6f636b2d6b6579776f72642d6661636520323531203329",
    );
}

#[test]
fn terminal_fontifies_visible_lisp_below_combining_characters() {
    terminal_case(
        "elisp-combining-fontification",
        "28666f6e742d6c6f636b2d6b6579776f72642d66616365203129",
    );
}

#[test]
fn terminal_fontifies_visible_lisp_in_a_narrow_split() {
    terminal_case(
        "elisp-split-fontification",
        "28666f6e742d6c6f636b2d6b6579776f72642d66616365203129",
    );
}

#[test]
fn terminal_fontifies_visible_lisp_below_truncated_lines() {
    terminal_case(
        "elisp-truncated-fontification",
        "28666f6e742d6c6f636b2d6b6579776f72642d66616365203129",
    );
}

#[test]
fn terminal_elisp_mode_fontifies_after_initializing_the_derived_mode() {
    terminal_case(
        "elisp-edit",
        "28353720666f6e742d6c6f636b2d6b6579776f72642d66616365202228646566756e2073616d706c65202878290a202028696620780a202020202020286c697374205c22e697a5e69cace8aa9e5c222078290a202020206e696c29290a2229",
    );
}

#[test]
fn terminal_triple_click_falls_back_to_the_double_click_binding() {
    terminal_case("terminal-triple-click", "2832203329");
}

#[test]
fn terminal_double_click_selects_the_word_and_records_the_mouse_event() {
    terminal_case("terminal-double-click", "2836203120742022616c70686122207429");
}

#[test]
fn terminal_mouse_confirmation_accepts_a_popup_menu_choice() {
    terminal_case("terminal-mouse-confirmation", "31");
}

#[test]
fn terminal_mouse_release_selects_the_highlighted_popup_item() {
    terminal_case("terminal-mouse-confirmation-click", "31");
}

#[test]
fn terminal_mouse_wheel_moves_the_popup_selection() {
    terminal_case("terminal-mouse-confirmation-wheel", "30");
}

#[test]
fn terminal_popup_menu_calls_the_configured_lisp_function() {
    terminal_case("terminal-popup-function", "28637573746f6d20686f6f6b20287420742929");
}

#[test]
fn terminal_popup_menu_records_and_replays_keyboard_macro_keys() {
    terminal_case("terminal-popup-macro", "2828332031303920313329202863686f73656e2063686f73656e29207175697429");
}

#[test]
fn terminal_popup_menu_records_selection_in_input_history() {
    terminal_case(
        "terminal-popup-history",
        "287365636f6e64203133203131342031332034205b332031313420646f776e2031335d205b32372039312036362031335d20313329",
    );
}

#[test]
fn terminal_popup_menu_redraws_after_a_resize_without_another_key() {
    terminal_case("terminal-popup-resize", "2863686f73656e20323820393029");
}

#[test]
fn terminal_sit_for_updates_the_frame_when_the_terminal_resizes() {
    terminal_case("resize-during-sit-for", "28283234203830292074202832382039302929");
}

#[test]
fn terminal_sleep_for_updates_the_frame_when_the_terminal_resizes() {
    terminal_case("resize-during-sleep-for", "2828323420383029206e696c202832382039302929");
}

#[test]
fn terminal_explicit_redisplay_uses_the_current_size_without_input() {
    terminal_case("resize-during-redisplay", "28283234203830292074202832382039302929");
}

#[test]
fn startup_ansi256_quantizes_rgb_on_a_truecolor_terminal() {
    terminal_case("startup-ansi256", "28323536203235362032353629");
}

#[test]
fn startup_ansi8_limits_reported_and_rendered_colors() {
    terminal_case("startup-ansi8", "28382038203829");
}

#[test]
fn startup_hook_quit_leaves_the_terminal_editor_running() {
    terminal_case("startup-hook-quit", "656469746f722d7265616479");
}

#[test]
fn startup_early_options_preserve_user_init_and_file_arguments() {
    terminal_case(
        "startup-init-order",
        "28286561726c7920696e697420617267756d656e7420737461727475702d686f6f6b2920742022626c7565222022726564222022626c75652220227265642229",
    );
}

#[test]
fn terminal_read_event_signals_the_configured_quit_with_or_without_timeout() {
    terminal_case("untimed-quit-event", "2832382037203a7175697420283238206e696c29203a7175697420323829");
}

#[test]
fn terminal_resize_preserves_split_window_proportions() {
    terminal_case(
        "resize-split-windows",
        "282838302032342028282830203020333020392920312031202830203029292028283020392033302032332920312039202838203029292028283330203020383020323329203120313620283135203029292929202836332031392028282830203020323420372920312031202830203029292028283020372032342031382920312039202838203029292028283234203020363320313829203120313620283135203029292929202839372033352028282830203020333620313329203120312028302030292920282830203133203336203334292031203920283820302929202828333620302039372033342920312031362028313520302929292929",
    );
}

#[test]
fn terminal_resize_respects_fixed_window_width() {
    terminal_case(
        "resize-fixed-window",
        "282838302032342028282830203020333020392920312031202830203029292028283020392033302032332920312039202838203029292028283330203020383020323329203120313620283135203029292929202836332031392028282830203020313320372920312031202830203029292028283020372031332031382920312039202836203029292028283133203020363320313829203120313620283135203029292929202839372033352028282830203020343720313329203120312028302030292920282830203133203437203334292031203920283620302929202828343720302039372033342920312031362028313520302929292929",
    );
}

#[test]
fn terminal_resize_preserves_windows_when_the_layout_cannot_fit() {
    terminal_case(
        "resize-too-small",
        concat!(
            "282838302032342028282830203020333020342920312031202830203029292028283020342033302039292031203120",
            "283020302929202828302039203330203233292031203920283820302929202828333020302038302032332920312031",
            "362028313520302929292920283535203139202828283020302032312034292031203120283020302929202828302034",
            "203231203829203120312028302030292920282830203820323120313829203120392028382030292920282832312030",
            "203535203138292031203136202831352030292929292028362034202828283020302032312034292031203120283020",
            "302929202828302034203231203829203120312028302030292920282830203820323120313829203120392028382030",
            "292920282832312030203535203138292031203136202831352030292929292028393720333520282828302030203633",
            "203629203120312028302030292920282830203620363320313329203120312028302030292920282830203133203633",
            "203334292031203920283820302929202828363320302039372033342920312031362028313520302929292929",
        ),
    );
}

#[test]
fn terminal_minibuffer_scrolls_when_the_layout_cannot_fit() {
    terminal_case("resize-tiny-minibuffer", "28226162636465666768696a6b6c22207429");
}

#[test]
fn terminal_redraws_active_minibuffer_on_resize_without_another_key() {
    terminal_case(
        "resize-live-minibuffer",
        "28226162636465666768696a6b6c7a2220282836203420313520742920283937203335203135206e696c292929",
    );
}

#[test]
fn terminal_wrapped_minibuffer_preserves_the_root_window_minimum() {
    terminal_case(
        "resize-live-wrapped-minibuffer",
        "2822626567696e2d303132333435363738392d4142434445464748494a4b4c4d4e4f505152535455565758595a2d7461696c7a2220282832302031322035312031203339292028393720333520353120312031292929",
    );
}

#[test]
fn terminal_minibuffer_growth_uses_the_bottom_of_the_window_tree() {
    terminal_case(
        "resize-live-growing-minibuffer",
        concat!(
            "2822626567696e2d303132333435363738392d4142434445464748494a4b4c4d4e4f505152535455565758595a2d3031",
            "32333435363738392d6162636465666768696a6b6c6d6e6f707172737475767778797a2d313233343536373839302d74",
            "61696c7a2220282834352032342031303020332031202828302032312034352032342920283020302031312034292028",
            "302034203131203929202830203920313120323129202831312030203435203231292929202839372033352031303020",
            "322031202828302033332039372033352920283020302036332036292028302036203633203133292028302031332036",
            "332033332920283633203020393720333329292929202828302030203633203629202830203620363320313329202830",
            "20313320363320333429202836332030203937203334292929",
        ),
    );
}

#[test]
fn terminal_wrapped_minibuffer_retains_its_viewport_while_point_is_visible() {
    terminal_case(
        "resize-live-minibuffer-viewport",
        concat!(
            "2822626567696e2d303132333435363738392d4142434445464748494a4b4c4d4e4f505152535455565758595a2d3031",
            "32333435363738392d6162636465666768696a6b6c6d6e6f707172737475767778797a2d313233343536373839302d41",
            "42434445464748494a4b4c4d4e4f505152535455565758595a2d30317a32333435363738392d6162636465666768696a",
            "6b6c6d6e6f707172737475767778797a2d7461696c222028283435203234203136352032203839202828302032322034",
            "352032342920283020302031312034292028302034203131203929202830203920313120323229202831312030203435",
            "203232292929202834352032342031323520322038392028283020323220343520323429202830203020313120342920",
            "283020342031312039292028302039203131203232292028313120302034352032322929292028393720333520313235",
            "203220312028283020333320393720333529202830203020363320362920283020362036332031332920283020313320",
            "363320333329202836332030203937203333292929292028283020302036332036292028302036203633203133292028",
            "3020313320363320333429202836332030203937203334292929",
        ),
    );
}

#[test]
fn terminal_cancelling_an_expanded_minibuffer_restores_split_heights() {
    terminal_case(
        "resize-live-minibuffer-cancel",
        concat!(
            "287175697420226672657368222028283435203234203239372037203120282830203137203435203234292028302030",
            "203131203429202830203420313120392920283020392031312031372920283131203020343520313729292920283435",
            "203234203820312031202828302032332034352032342920283020302031312034292028302034203131203929202830",
            "203920313120323329202831312030203435203233292929292028283020302036332036292028302036203633203133",
            "2920283020313320363320333429202836332030203937203334292929",
        ),
    );
}

#[test]
fn terminal_resumed_minibuffer_recomputes_hscroll_after_nested_resize() {
    terminal_case(
        "recursive-minibuffer-resize",
        "28742028283120383020312031363520312031323429202832203830203120313520312030292028312031383020312031363520312030292929",
    );
}

#[test]
fn terminal_resize_updates_the_term_child() {
    terminal_case(
        "term-child-resize",
        "2830202251412d494e495449414c3a32312037390a51412d5445524d2d52454144590a51412d57494e43483a32392039350a2229",
    );
}

#[test]
fn read_key_sequence_prompts_without_logging() {
    terminal_case("key-sequence-prompt", "28226722206e696c206e696c29");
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
