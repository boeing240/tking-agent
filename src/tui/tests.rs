use std::collections::HashMap;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::input::ctrl_letter;
use crate::render::strip_ansi;
use crate::slash;

use super::input::{COMPLETION_VISIBLE, load_history, save_history};
use super::keys::{PagerOutcome, PickerOutcome, PickerState, apply_pager_key, chooser_key_ignored};
use super::text::{sanitize_paste, wrap_styled};
use super::theme::paint_bold;
use super::transcript::TranscriptView;
use super::*;

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn type_text(tui: &mut Tui, text: &str) {
    for ch in text.chars() {
        tui.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

fn panel_text(tui: &Tui, width: usize, height: usize) -> String {
    tui.frame_layout(width, height).rows.join("\n")
}

#[test]
fn transcript_output_wraps_and_never_leaves_the_region() {
    let mut tui = Tui::new();
    tui.size = Some((10, 6));
    tui.region_top = 4;
    tui.transcript_pos = (0, 0);
    let out = tui.emit_transcript("абвгд", 5, 4);
    assert!(out.contains("\x1b[1;1H"), "{out:?}");
    assert!(!out.contains("\r\n"), "{out:?}");
    assert_eq!(tui.transcript_pos, (0, 5));
    let out = tui.emit_transcript("е", 5, 4);
    assert!(out.contains("\r\n"), "{out:?}");
    assert_eq!(tui.transcript_pos, (1, 1));
    let out = tui.emit_transcript("a\nb", 8, 4);
    assert!(out.contains("a\r\n\x1b[Kb"), "{out:?}");
    assert_eq!(tui.transcript_pos, (2, 1));
    // at the bottom of the region new lines scroll the region instead of
    // writing past it
    tui.transcript_pos = (3, 0);
    tui.pending_wrap = false;
    let out = tui.emit_transcript("x\ny\n", 8, 4);
    assert!(!out.contains("\x1b[5;"), "{out:?}");
    assert_eq!(tui.transcript_pos, (3, 0));
}

#[test]
fn transcript_records_printed_and_streamed_lines_without_ansi() {
    let mut tui = Tui::new();
    tui.print_line("first\nsecond");
    tui.print_styled("styled", Some((1, 2, 3)));
    tui.stream_chunk("stream ");
    tui.stream_chunk("line\nnext");
    tui.end_stream();
    assert_eq!(
        tui.transcript,
        vec!["first", "second", "styled", "stream line", "next"]
    );
}

#[test]
fn transcript_lines_sanitize_controls_tabs_and_escapes() {
    let mut tui = Tui::new();
    tui.print_line("a\tb\rjunk\x1b[2~text\x1b]0;title\x07ok");
    tui.print_line("\x1b[2~real");
    assert_eq!(tui.transcript, vec!["a       bjunktextok", "real"]);
    let view = TranscriptView::new(&tui.transcript, 5, 3);
    assert!(
        view.rows
            .iter()
            .all(|row| row.chars().map(char_width).sum::<usize>() <= 5)
    );
    let lines = tui.transcript_lines(&view, 5, 3);
    let plain: Vec<String> = lines.iter().map(|line| strip_ansi(line)).collect();
    assert!(
        plain
            .iter()
            .all(|line| !line.contains('\t') && !line.contains('\r'))
    );
    assert!(plain.iter().any(|line| line.contains("a    ")));
}

#[test]
fn transcript_view_wraps_scrolls_and_searches() {
    let lines: Vec<String> = (0..20)
        .map(|index| format!("line {index} needle"))
        .collect();
    let mut view = TranscriptView::new(&lines, 40, 5);
    assert_eq!(view.rows.len(), 20);
    assert_eq!(view.max_offset(), 15);
    view.offset = view.max_offset();
    view.scroll_up(5);
    assert_eq!(view.offset, 10);
    view.scroll_down(100);
    assert_eq!(view.offset, 15);
    view.jump_to(10);
    assert_eq!(view.offset, 8);
    view.offset = 15;
    view.query = "NEEDLE".to_owned();
    view.refresh_matches();
    assert_eq!(view.matches, (0..20).collect::<Vec<_>>());
    assert_eq!(view.active, Some(15));
    assert_eq!(view.offset, 13);
    view.step_match(-1);
    assert_eq!(view.active, Some(14));
    view.step_match(1);
    assert_eq!(view.active, Some(15));
    view.step_match(10);
    assert_eq!(view.active, Some(5));
    view.query = "nothing".to_owned();
    view.refresh_matches();
    assert!(view.matches.is_empty());
    assert_eq!(view.active, None);
}

#[test]
fn pager_keys_scroll_search_and_close() {
    let lines: Vec<String> = (0..30).map(|index| format!("row {index}")).collect();
    let mut view = TranscriptView::new(&lines, 20, 5);
    view.offset = view.max_offset();
    fn press(view: &mut TranscriptView, code: KeyCode, mods: KeyModifiers) -> PagerOutcome {
        apply_pager_key(&key(code, mods), view)
    }
    assert_eq!(
        press(&mut view, KeyCode::PageUp, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 20);
    assert_eq!(
        press(&mut view, KeyCode::Home, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 0);
    assert_eq!(
        press(&mut view, KeyCode::End, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 25);
    assert_eq!(
        press(&mut view, KeyCode::Up, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 24);
    assert_eq!(
        press(&mut view, KeyCode::Down, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 25);
    assert_eq!(
        press(&mut view, KeyCode::PageUp, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 20);
    assert_eq!(
        press(&mut view, KeyCode::PageDown, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.offset, 25);
    assert_eq!(
        press(&mut view, KeyCode::Char('/'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert!(view.searching);
    assert_eq!(
        press(&mut view, KeyCode::Char('2'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.query, "2");
    assert_eq!(
        view.matches,
        vec![2, 12, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29]
    );
    assert_eq!(view.active, Some(7));
    assert_eq!(
        press(&mut view, KeyCode::Char('9'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.query, "29");
    assert_eq!(view.matches, vec![29]);
    assert_eq!(
        press(&mut view, KeyCode::Backspace, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_eq!(view.query, "2");
    assert_eq!(
        press(&mut view, KeyCode::Enter, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert!(!view.searching);
    assert_eq!(view.query, "2");
    let active = view.active_row();
    assert_eq!(
        press(&mut view, KeyCode::Char('n'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_ne!(view.active_row(), active);
    let active = view.active_row();
    assert_eq!(
        press(&mut view, KeyCode::Char('т'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_ne!(view.active_row(), active);
    let active = view.active_row();
    assert_eq!(
        press(&mut view, KeyCode::Char('N'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_ne!(view.active_row(), active);
    let active = view.active_row();
    assert_eq!(
        press(&mut view, KeyCode::Char('Т'), KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert_ne!(view.active_row(), active);
    assert_eq!(
        press(&mut view, KeyCode::Char('а'), KeyModifiers::CONTROL),
        PagerOutcome::Continue
    );
    assert!(view.searching);
    assert_eq!(view.query, "");
    assert_eq!(
        press(&mut view, KeyCode::Char('с'), KeyModifiers::CONTROL),
        PagerOutcome::Close
    );
    assert!(view.searching);
    assert_eq!(
        press(&mut view, KeyCode::Esc, KeyModifiers::NONE),
        PagerOutcome::Continue
    );
    assert!(!view.searching);
    assert_eq!(
        press(&mut view, KeyCode::Esc, KeyModifiers::NONE),
        PagerOutcome::Close
    );
    assert_eq!(
        press(&mut view, KeyCode::Char('й'), KeyModifiers::NONE),
        PagerOutcome::Close
    );
    assert_eq!(
        press(&mut view, KeyCode::Char('c'), KeyModifiers::CONTROL),
        PagerOutcome::Close
    );
}
#[test]
fn page_keys_and_ctrl_f_open_the_transcript() {
    let mut tui = Tui::new();
    assert_eq!(
        tui.handle_key(key(KeyCode::PageUp, KeyModifiers::NONE)),
        InputAction::Browse {
            search: false,
            scroll_up: true
        }
    );
    assert_eq!(
        tui.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE)),
        InputAction::Browse {
            search: false,
            scroll_up: false
        }
    );
    assert_eq!(
        tui.handle_key(key(KeyCode::Char('f'), KeyModifiers::CONTROL)),
        InputAction::Browse {
            search: true,
            scroll_up: false
        }
    );
}

#[test]
fn ctrl_shortcuts_follow_the_physical_key_on_the_russian_layout() {
    assert_eq!(
        ctrl_letter(&key(KeyCode::Char('а'), KeyModifiers::CONTROL)),
        Some('f')
    );
    assert_eq!(
        ctrl_letter(&key(KeyCode::Char('А'), KeyModifiers::CONTROL)),
        Some('f')
    );
    assert_eq!(
        ctrl_letter(&key(KeyCode::Char('с'), KeyModifiers::CONTROL)),
        Some('c')
    );
    assert_eq!(
        ctrl_letter(&key(KeyCode::Char('f'), KeyModifiers::NONE)),
        None
    );
    let mut tui = Tui::new();
    assert_eq!(
        tui.handle_key(key(KeyCode::Char('а'), KeyModifiers::CONTROL)),
        InputAction::Browse {
            search: true,
            scroll_up: false
        }
    );
    type_text(&mut tui, "two words");
    tui.handle_key(key(KeyCode::Char('ц'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "two ");
    assert_eq!(
        tui.handle_key(key(KeyCode::Char('с'), KeyModifiers::CONTROL)),
        InputAction::Exit
    );
}

#[test]
fn transcript_view_wraps_long_and_empty_lines() {
    let view = TranscriptView::new(&["abcdefghij".to_owned()], 4, 3);
    assert_eq!(view.rows, vec!["abcd", "efgh", "ij"]);
    let view = TranscriptView::new(&["".to_owned()], 10, 3);
    assert_eq!(view.rows, vec![""]);
    let view = TranscriptView::new(&["日".to_owned()], 1, 3);
    assert_eq!(view.rows, vec![" "]);
}

#[test]
fn wrap_styled_passes_escapes_and_wraps_tabs() {
    let rows = wrap_styled("\x1b[31mab\x1b[0mcd", 2);
    assert_eq!(rows, vec!["\x1b[31mab\x1b[0m", "cd"]);
    let rows = wrap_styled("a\x1b]0;t\x1b\\b", 1);
    assert_eq!(rows, vec!["a\x1b]0;t\x1b\\", "b"]);
    let rows = wrap_styled("\x1bP1;2q\x1b\\x", 5);
    assert_eq!(rows, vec!["\x1bP1;2q\x1b\\x"]);
    let rows = wrap_styled("\x1bZab", 2);
    assert_eq!(rows, vec!["\x1bZab"]);
    let rows = wrap_styled("1234567\tx", 8);
    assert_eq!(rows, vec!["1234567 ", "x"]);
}

#[test]
fn emit_transcript_passes_escapes_without_taking_cells() {
    let mut tui = Tui::new();
    let out = tui.emit_transcript("\x1b[31mab\x1b[0m", 4, 4);
    assert_eq!(out, "\x1b[1;1H\x1b[31mab\x1b[0m");
    assert_eq!(tui.transcript_pos, (0, 2));
    let out = tui.emit_transcript("\x1b]0;t\x1b\\c", 4, 4);
    assert_eq!(out, "\x1b[1;3H\x1b]0;t\x1b\\c");
    assert_eq!(tui.transcript_pos, (0, 3));
    tui.transcript_pos = (0, 0);
    tui.pending_wrap = false;
    let out = tui.emit_transcript("日", 1, 4);
    assert_eq!(out, "\x1b[1;1H ");
    assert_eq!(tui.transcript_pos, (0, 1));
    assert!(tui.pending_wrap);
}

#[test]
fn parses_hex_colors_and_builds_theme() {
    assert_eq!(parse_hex("#1a2B3c"), Some((0x1a, 0x2b, 0x3c)));
    assert_eq!(parse_hex("bad"), None);
    let mut map = HashMap::new();
    map.insert("TKING_THEME_FOREGROUND".to_owned(), "#ffffff".to_owned());
    map.insert("TKING_THEME_ANSI_4".to_owned(), "#0000ff".to_owned());
    let theme = Theme::from_map(&map);
    assert_eq!(theme.fg, Some((255, 255, 255)));
    assert_eq!(theme.accent, Some((0, 0, 255)));
    assert_eq!(theme.keyword, Some((0, 0, 255)));
    assert_eq!(theme.string, Some((0, 0, 255)));
    assert_eq!(theme.number, Some((0, 0, 255)));
    map.insert("TKING_THEME_ANSI_5".to_owned(), "#ff00ff".to_owned());
    map.insert("TKING_THEME_ANSI_2".to_owned(), "#00ff00".to_owned());
    map.insert("TKING_THEME_ANSI_6".to_owned(), "#00ffff".to_owned());
    let theme = Theme::from_map(&map);
    assert_eq!(theme.keyword, Some((255, 0, 255)));
    assert_eq!(theme.string, Some((0, 255, 0)));
    assert_eq!(theme.number, Some((0, 255, 255)));
    assert_eq!(paint("x", Some((1, 2, 3))), "\x1b[38;2;1;2;3mx\x1b[0m");
}

#[test]
fn enter_submits_and_shift_enter_inserts_newline() {
    let mut tui = Tui::new();
    type_text(&mut tui, "hello");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
    type_text(&mut tui, "world");
    assert_eq!(tui.input, "hello\nworld");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("hello\nworld".to_owned()));
    assert_eq!(tui.input, "");
}

#[test]
fn history_navigation_restores_the_draft() {
    let mut tui = Tui::new();
    type_text(&mut tui, "first");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    type_text(&mut tui, "second");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    type_text(&mut tui, "draft");
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.input, "second");
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.input, "first");
    tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(tui.input, "second");
    tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(tui.input, "draft");
}

#[test]
fn history_persists_last_200_entries_to_disk() {
    let dir = std::env::temp_dir().join(format!("tking-agent-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("history");
    let mut entries: Vec<String> = (0..250).map(|index| format!("cmd {index}")).collect();
    entries.push("multi\nline".to_owned());
    save_history(&path, &entries).unwrap();
    let loaded = load_history(&path);
    assert_eq!(loaded.len(), 200);
    assert_eq!(loaded.first().unwrap(), "cmd 51");
    assert_eq!(loaded.last().unwrap(), "multi\nline");

    let mut tui = Tui::new();
    tui.history_path = path.clone();
    tui.raw = true;
    type_text(&mut tui, "saved-input");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let saved = load_history(&path);
    assert_eq!(saved.last().unwrap(), "saved-input");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn typing_repaints_the_input_without_clearing_the_screen() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    let _ = tui.render_panel(80, 24);
    for ch in "ыыыыы".chars() {
        tui.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
        let draw = tui.render_panel(80, 24);
        assert!(!draw.contains("\x1b[J"), "no full clear on a key: {draw:?}");
        assert!(!draw.contains("\x1b[2J"), "{draw:?}");
        assert!(draw.starts_with("\x1b[?2026h"), "{draw:?}");
        assert!(draw.ends_with("\x1b[?2026l"), "{draw:?}");
        assert!(!draw.contains("\x1b[1A"), "{draw:?}");
        assert_eq!(
            draw.matches("\x1b[2K").count(),
            1,
            "only the input row is cleared and repainted: {draw:?}"
        );
        assert!(draw.contains("\x1b[23;1H\x1b[2K"), "{draw:?}");
        assert!(draw.contains('ы'), "{draw:?}");
        assert!(!draw.contains("agent 0.8.0"), "{draw:?}");
        let layout = tui.frame_layout(80, 24);
        assert!(
            layout.rows[layout.rows.len() - 2].contains('ы'),
            "the input is the row above the model row: {layout:?}"
        );
        assert!(
            layout.rows[layout.rows.len() - 1].contains("agent 0.8.0"),
            "the model row is the bottom row: {layout:?}"
        );
        assert_eq!(
            layout.cursor.map(|cursor| cursor.0),
            Some(layout.rows.len() - 2)
        );
    }
}

#[test]
fn live_layout_tracks_wrapped_and_multiline_input() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    type_text(&mut tui, "привет");
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.cursor, Some((0, 8)));
    assert_eq!(layout.rows.len(), 2, "one input row above the model row");

    tui.input = "1234567890123".to_owned();
    tui.cursor = 13;
    let layout = tui.frame_layout(10, 24);
    assert_eq!(layout.rows.len(), 3, "two input rows above the model row");
    assert_eq!(layout.cursor, Some((1, 5)));
    assert!(layout.rows[0].contains("> 12345678"), "{layout:?}");
    assert!(layout.rows[1].contains("90123"), "{layout:?}");

    tui.input = "ab\ncd".to_owned();
    tui.cursor = 5;
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.cursor, Some((1, 2)));
    assert_eq!(layout.rows.len(), 3);
    tui.cursor = 1;
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.cursor, Some((0, 3)));

    let lines: Vec<String> = (0..20).map(|index| format!("row{index}")).collect();
    tui.input = lines.join("\n");
    tui.cursor = tui.input.chars().count();
    let layout = tui.frame_layout(80, 24);
    assert_eq!(
        layout.rows.len(),
        8 + 1,
        "input is capped at eight rows plus the model row"
    );
    let (row, _) = layout.cursor.unwrap();
    assert!(row < layout.rows.len() - 1);
    assert!(layout.rows[row].contains("row19"), "{layout:?}");
}

#[test]
fn status_is_truncated_by_cells_not_chars() {
    let mut tui = Tui::new();
    tui.status = "日本語のステータス".to_owned();
    let (line, width) = tui.status_line_with_width(9);
    assert_eq!(width, 8);
    assert_eq!(line, "日本語の");
}

#[test]
fn status_compresses_the_right_side_on_narrow_width() {
    let mut tui = Tui::new();
    tui.status = "agent 0.2.0 · p/m · exec".to_owned();
    tui.status_right = vec![
        "tokens 10/20".to_owned(),
        "$0.0010".to_owned(),
        "pane 2".to_owned(),
        "cwd tking".to_owned(),
        "todo 1/3".to_owned(),
    ];
    let full = tui.status_right.join(" · ");
    let expected_width = tui.status.chars().count() + 1 + full.chars().count();
    let (line, width) = tui.status_line_with_width(expected_width);
    assert_eq!(width, expected_width);
    assert!(line.contains(&full));

    let (line, width) = tui.status_line_with_width(expected_width - 5);
    assert!(width <= expected_width - 5);
    assert!(line.contains("agent 0.2.0 · p/m · exec"));
    assert!(!line.contains("tokens 10/20"), "{line}");
    assert!(line.contains("cwd tking"), "{line}");

    let (line, width) = tui.status_line_with_width(10);
    assert_eq!(width, 10);
    assert_eq!(line, "agent 0.2.");
}

#[test]
fn plan_mode_is_highlighted_in_the_status() {
    let mut tui = Tui::new();
    tui.theme.accent = Some((0, 0, 255));
    tui.theme.dim = Some((128, 128, 128));
    tui.status = "agent 0.2.0 · p/m · PLAN".to_owned();
    tui.status_plan = true;
    let (line, _) = tui.status_line_with_width(80);
    assert!(line.contains("\x1b[38;2;0;0;255mPLAN\x1b[0m"), "{line}");
}

#[test]
fn phase_row_replaces_the_input_and_survives_a_narrow_terminal() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.2.0 · p/m · exec".to_owned();
    let plain = tui.frame_layout(80, 24);
    assert!(plain.rows.last().unwrap().contains("agent 0.2.0"));
    assert!(plain.rows[plain.rows.len() - 2].contains("> "));
    tui.set_phase("running shell");
    let with_phase = tui.frame_layout(80, 24);
    assert!(
        with_phase.rows[with_phase.rows.len() - 2].contains("running shell…"),
        "{with_phase:?}"
    );
    assert!(with_phase.rows.last().unwrap().contains("agent 0.2.0"));
    assert!(with_phase.hidden);
    let narrow = tui.frame_layout(5, 24);
    let row = strip_ansi(&narrow.rows[narrow.rows.len() - 2]);
    assert!(row.chars().map(char_width).sum::<usize>() <= 5, "{row:?}");
    tui.clear_phase();
    let idle = tui.frame_layout(80, 24);
    assert!(!idle.rows[idle.rows.len() - 2].contains("running shell"));
    let mut tui = Tui::new();
    tui.input = "hi".to_owned();
    tui.cursor = 2;
    for width in 0..5 {
        let _ = tui.render_panel(width, 24);
        let _ = tui.frame_layout(width, 24);
        let _ = tui.status_line_with_width(width);
    }
    for height in 0..4 {
        let _ = tui.frame_layout(80, height);
    }
}

#[test]
fn model_row_keeps_background_badges_during_a_phase() {
    let mut tui = Tui::new();
    tui.size = Some((120, 24));
    tui.status = "agent 0.3.2 · fixture2/fixture-model-2 · exec".to_owned();
    tui.status_right = vec![
        "tokens 10/20".to_owned(),
        "$0.0010".to_owned(),
        "pane 2".to_owned(),
        "tking".to_owned(),
        "todo 1/3".to_owned(),
        "bg 1".to_owned(),
        "agents 2".to_owned(),
    ];
    tui.set_phase("thinking");
    let layout = tui.frame_layout(120, 24);
    let phase = &layout.rows[layout.rows.len() - 2];
    assert!(phase.contains("thinking…"), "{phase}");
    let line = layout.rows.last().unwrap();
    let badge = line.find("bg 1").unwrap_or_else(|| panic!("{line}"));
    let agents = line.find("agents 2").unwrap_or_else(|| panic!("{line}"));
    let status = line.find("agent 0.3.2").unwrap_or_else(|| panic!("{line}"));
    assert!(badge > status, "{line}");
    assert!(agents > status, "{line}");
    assert!(badge < agents, "{line}");
    assert_eq!(line.matches("bg 1").count(), 1, "{line}");
    assert_eq!(line.matches("agents 2").count(), 1, "{line}");
    tui.clear_phase();
    let idle = tui.frame_layout(140, 24);
    let idle = idle.rows.last().unwrap();
    assert!(idle.contains("bg 1"), "{idle}");
    assert!(idle.contains("agents 2"), "{idle}");
    assert!(
        idle.find("bg 1").unwrap() > idle.find("agent 0.3.2").unwrap(),
        "{idle}"
    );
}

#[test]
fn editing_and_escape_work() {
    let mut tui = Tui::new();
    type_text(&mut tui, "abc");
    tui.handle_key(key(KeyCode::Left, KeyModifiers::NONE));
    tui.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(tui.input, "ac");
    assert_eq!(tui.cursor, 1);
    tui.handle_key(key(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(tui.input, "a");
    assert_eq!(
        tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE)),
        InputAction::None
    );
    assert_eq!(tui.input, "");
    assert_eq!(
        tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE)),
        InputAction::Cancel
    );
    assert_eq!(
        tui.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        InputAction::Exit
    );
}

#[test]
fn word_and_line_editing_shortcuts_work() {
    let mut tui = Tui::new();
    type_text(&mut tui, "one two three");
    tui.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "one two ");
    tui.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "one ");
    tui.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "");

    type_text(&mut tui, "alpha beta gamma");
    for _ in 0..2 {
        tui.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL));
    }
    assert_eq!(tui.cursor, 6, "cursor lands at the start of `beta`");
    tui.handle_key(key(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(tui.cursor, 10, "cursor lands at the end of `beta`");
    tui.handle_key(key(KeyCode::Home, KeyModifiers::NONE));
    tui.handle_key(key(KeyCode::Char('k'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "");

    type_text(&mut tui, "first line\nsecond");
    tui.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL));
    tui.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(tui.cursor, 11);
    tui.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "first line\nsecond");
}

#[test]
fn multiline_up_and_down_move_the_cursor_before_history() {
    let mut tui = Tui::new();
    type_text(&mut tui, "old");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    type_text(&mut tui, "ab");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
    type_text(&mut tui, "cd");
    assert_eq!(tui.input, "ab\ncd");
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.cursor, 2, "moved to the end of the first line");
    assert_eq!(tui.input, "ab\ncd");
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.input, "old", "at the first line Up goes to history");
    tui.input = "ab\ncd".to_owned();
    tui.cursor = 0;
    tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(tui.cursor, 3, "moved to the start of the second line");
    tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(tui.cursor, 5);
}

#[test]
fn completion_filters_commands_accepts_and_closes() {
    let mut tui = Tui::new();
    tui.providers = vec!["openai".to_owned(), "starimg".to_owned()];
    tui.sessions = vec![("abc123".to_owned(), "fix the bug".to_owned())];
    type_text(&mut tui, "/");
    let state = tui.completion().unwrap();
    assert_eq!(state.items.len(), slash::COMMANDS.len());
    assert_eq!(state.span, (0, 1));
    type_text(&mut tui, "mo");
    let state = tui.completion().unwrap();
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].label, "/model");
    tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(tui.input, "/model ");
    let state = tui.completion().unwrap();
    assert_eq!(state.items.len(), 2);
    assert_eq!(state.selected, 0);
    tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(tui.completion().unwrap().selected, 1);
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.completion().unwrap().selected, 1);
    tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(tui.input, "/model starimg");
    assert!(tui.completion().is_some());
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("/model starimg".to_owned()));

    type_text(&mut tui, "/resume ab");
    let state = tui.completion().unwrap();
    assert_eq!(state.items[0].label, "abc123");
    tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(tui.input, "/resume abc123");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("/resume abc123".to_owned()));

    type_text(&mut tui, "/fork ab");
    let state = tui.completion().unwrap();
    assert_eq!(state.items[0].label, "abc123");
    tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(tui.input, "/fork abc123");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("/fork abc123".to_owned()));

    type_text(&mut tui, "/mod");
    assert!(tui.completion().is_some());
    tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(tui.completion().is_none());
    assert_eq!(tui.input, "/mod");
    tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(tui.input, "");
}

#[test]
fn completion_lists_profiles_before_providers_for_model() {
    let mut tui = Tui::new();
    tui.profiles = vec!["smol".to_owned()];
    tui.providers = vec!["openai".to_owned()];
    type_text(&mut tui, "/model ");
    let state = tui.completion().unwrap();
    assert_eq!(state.items.len(), 2);
    assert_eq!(state.items[0].label, "smol");
    assert_eq!(state.items[0].detail, "profile");
    assert_eq!(state.items[1].label, "openai");
    assert_eq!(state.items[1].detail, "provider");
    type_text(&mut tui, "s");
    let state = tui.completion().unwrap();
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].label, "smol");
}

#[test]
fn completion_includes_custom_commands() {
    let mut tui = Tui::new();
    tui.custom_commands = vec![slash::CustomCommand {
        name: "review".to_owned(),
        description: "Review changes".to_owned(),
        template: "Look at $ARGUMENTS".to_owned(),
    }];
    type_text(&mut tui, "/rev");
    let state = tui.completion().unwrap();
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].label, "/review");
    assert_eq!(state.items[0].detail, "Review changes");
    tui.handle_key(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(tui.input, "/review ");
}

#[test]
fn completion_overlay_sits_above_the_input_and_shrinks_the_region() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    type_text(&mut tui, "/");
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.rows.len(), COMPLETION_VISIBLE + 2);
    assert_eq!(layout.top, 24 - COMPLETION_VISIBLE - 2);
    assert!(layout.rows[0].contains("/model"), "{layout:?}");
    assert!(
        layout.rows[COMPLETION_VISIBLE].contains("> /"),
        "{layout:?}"
    );
    let draw = tui.render_panel(80, 24);
    assert!(draw.contains("/model"), "{draw}");
    tui.input = "/model ".to_owned();
    tui.cursor = 7;
    tui.providers = vec!["a".to_owned()];
    tui.refresh_completion();
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.rows.len(), 3);
    assert!(layout.rows[0].contains("provider"), "{layout:?}");
}

#[test]
fn pager_exit_restores_the_region_and_repaints_the_panel() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    tui.record_text("one\ntwo");
    tui.transcript_pos = (2, 0);
    tui.transcript_rows = 2;
    let _ = tui.render_panel(80, 24);
    // What the alternate screen leaves behind: region and panel forgotten.
    tui.region_top = 0;
    tui.drawn = None;
    tui.restore_panel();
    assert_eq!(tui.region_top, 22);
    assert_eq!(
        tui.transcript_pos,
        (2, 0),
        "the transcript continues where it stopped, not at the bottom"
    );
    assert_eq!(tui.transcript_rows, 2);
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!(panel.rows.len(), 2);
    assert_eq!(panel.top, 22);
    assert!(panel.rows.last().unwrap().contains("agent 0.8.0"));
}

#[test]
fn panel_diff_skips_unchanged_rows() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    type_text(&mut tui, "hi");
    let first = tui.render_panel(80, 24);
    assert!(first.contains("agent 0.8.0"), "{first}");
    assert!(
        first.contains("\x1b[1;22r"),
        "the region ends above the panel: {first:?}"
    );
    assert_eq!(
        tui.render_panel(80, 24),
        "",
        "unchanged frame is not written"
    );
    type_text(&mut tui, "!");
    let frame = tui.render_panel(80, 24);
    assert!(!frame.contains("\x1b[J"), "{frame:?}");
    assert_eq!(
        frame.matches("\x1b[2K").count(),
        1,
        "only the input row is cleared and repainted: {frame:?}"
    );
    assert!(frame.contains("\x1b[23;1H\x1b[2K> hi!"), "{frame:?}");
    assert!(
        !frame.contains("agent 0.8.0"),
        "the model row stays untouched: {frame:?}"
    );
    assert!(
        frame.contains("\x1b[23;1H"),
        "the input row is above the bottom model row: {frame:?}"
    );
}

#[test]
fn overlay_rows_shrink_and_clear_when_the_list_narrows() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    type_text(&mut tui, "/");
    let first = tui.render_panel(80, 24);
    assert!(first.contains("/model"), "{first}");
    assert!(first.contains("\x1b[1;16r"), "{first:?}");
    assert_eq!(
        tui.drawn.as_ref().unwrap().rows.len(),
        COMPLETION_VISIBLE + 2
    );
    assert_eq!(tui.drawn.as_ref().unwrap().top, 24 - COMPLETION_VISIBLE - 2);
    type_text(&mut tui, "mo");
    let frame = tui.render_panel(80, 24);
    assert!(
        frame.contains("\x1b[1;21r"),
        "the region grows back: {frame:?}"
    );
    assert!(
        frame.contains("\x1b[2K"),
        "freed rows are cleared: {frame:?}"
    );
    assert_eq!(tui.drawn.as_ref().unwrap().rows.len(), 3);
    assert_eq!(tui.drawn.as_ref().unwrap().top, 21);
    tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
    let frame = tui.render_panel(80, 24);
    assert!(frame.contains("\x1b[1;22r"), "{frame:?}");
    assert_eq!(tui.drawn.as_ref().unwrap().rows.len(), 2);
}

#[test]
fn a_stale_region_after_a_resize_is_repainted_in_full() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    tui.record_text("alpha\nbeta");
    tui.transcript_pos = (2, 0);
    tui.transcript_rows = 2;
    let _ = tui.render_panel(80, 24);
    // The terminal changed size but no resize event was handled yet: the
    // next frame must not paint the new size into the old region.
    tui.size = Some((40, 10));
    let frame = tui.render_panel(40, 10);
    assert!(frame.contains("\x1b[1;8r"), "{frame:?}");
    assert!(
        frame.contains("\x1b[7;1H\x1b[2K") && frame.contains("\x1b[8;1H\x1b[2K"),
        "stale rows are cleared: {frame:?}"
    );
    assert!(
        frame.contains("alpha") && frame.contains("beta"),
        "{frame:?}"
    );
    assert_eq!(tui.region_top, 8);
    assert_eq!(tui.transcript_pos, (2, 0));
    assert_eq!(tui.transcript_rows, 2);
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!((panel.width, panel.height, panel.top), (40, 10, 8));
    assert_eq!(
        tui.resize_sequence(),
        "",
        "a resize after the repaint has nothing left to do"
    );
}

#[test]
fn pager_exit_after_a_resize_clears_stale_rows_and_reflows() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    tui.record_text("a line that wraps at the narrower width");
    tui.transcript_pos = (1, 0);
    tui.transcript_rows = 1;
    let _ = tui.render_panel(80, 24);
    tui.size = Some((20, 8));
    tui.region_top = 0;
    tui.restore_panel();
    assert_eq!(tui.region_top, 6);
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!((panel.width, panel.height, panel.top), (20, 8, 6));
    assert_eq!(panel.rows.len(), 2);
    assert_eq!(
        tui.transcript_pos,
        (2, 0),
        "the tail was reflowed to 2 rows"
    );
    assert_eq!(tui.transcript_rows, 2);
}

#[test]
fn resize_recomputes_the_region_and_repaints_the_panel() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    type_text(&mut tui, "hi");
    let _ = tui.render_panel(80, 24);
    tui.size = Some((40, 10));
    let sequence = tui.resize_sequence();
    assert!(sequence.contains("\x1b[1;8r"), "{sequence:?}");
    assert!(
        sequence.contains("\x1b[7;1H\x1b[2K") && sequence.contains("\x1b[8;1H\x1b[2K"),
        "stale panel rows are cleared: {sequence:?}"
    );
    assert_eq!(tui.region_top, 8);
    assert_eq!(tui.transcript_pos, (0, 0));
    assert_eq!(tui.transcript_rows, 0);
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!(panel.width, 40);
    assert_eq!(panel.height, 10);
    assert_eq!(panel.top, 8);
    assert!(
        sequence.contains("\x1b[9;1H"),
        "the panel moved to the bottom: {sequence:?}"
    );
}

#[test]
fn resize_keeps_a_short_transcript_in_place_and_reflows_the_width() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.record_text("alpha\nbeta\ngamma");
    tui.transcript_pos = (3, 0);
    tui.transcript_rows = 3;
    let _ = tui.render_panel(80, 24);

    tui.size = Some((60, 24));
    let sequence = tui.resize_sequence();
    assert_eq!(tui.region_top, 22);
    assert_eq!(
        tui.transcript_pos,
        (3, 0),
        "a width-only resize keeps the cursor after the transcript"
    );
    assert_eq!(tui.transcript_rows, 3);
    for (index, line) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let row = format!("\x1b[{};1H\x1b[2K{line}", index + 1);
        assert!(sequence.contains(&row), "{row:?} missing in {sequence:?}");
    }

    tui.size = Some((60, 8));
    let sequence = tui.resize_sequence();
    assert_eq!(tui.region_top, 6);
    assert_eq!(tui.transcript_pos, (3, 0));
    assert_eq!(tui.transcript_rows, 3);
    assert!(sequence.contains("\x1b[1;6r"), "{sequence:?}");
}

#[test]
fn resize_during_a_turn_recomputes_the_region_and_repaints_the_transcript() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    tui.record_text("first\nsecond");
    tui.transcript_pos = (2, 0);
    tui.transcript_rows = 2;
    let _ = tui.render_panel(80, 24);
    tui.begin_turn();
    let _ = tui.render_panel(80, 24);
    assert!(
        tui.drawn.as_ref().unwrap().hidden,
        "phase row has no cursor"
    );

    tui.size = Some((40, 10));
    let sequence = tui.resize_sequence();
    assert_eq!(tui.region_top, 8);
    assert_eq!(tui.transcript_pos, (2, 0));
    assert_eq!(tui.transcript_rows, 2);
    assert!(sequence.contains("\x1b[1;8r"), "{sequence:?}");
    assert!(sequence.contains("first"), "{sequence:?}");
    assert!(sequence.contains("second"), "{sequence:?}");
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!(panel.width, 40);
    assert_eq!(panel.height, 10);
    assert_eq!(panel.top, 8);
    assert!(panel.rows.last().unwrap().contains("agent 0.8.0"));
    assert!(panel.hidden);
}

#[test]
fn modal_rows_expand_the_panel_and_restore_it_on_close() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    let _ = tui.render_panel(80, 24);
    assert_eq!(tui.drawn.as_ref().unwrap().top, 22);
    tui.show_modal(
        vec![
            "Choose a model".to_owned(),
            "▸ 1. smol".to_owned(),
            "  2. slow".to_owned(),
        ],
        None,
    );
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!(panel.rows.len(), 4, "three modal rows and the model row");
    assert_eq!(panel.top, 20);
    assert!(panel.rows[0].contains("Choose a model"));
    assert!(panel.rows.last().unwrap().contains("agent 0.8.0"));
    assert!(panel.hidden);
    tui.close_modal();
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!(
        panel.rows.len(),
        2,
        "the input row and the model row are back"
    );
    assert_eq!(panel.top, 22);
    assert!(panel.rows[0].contains("> "));
    assert!(!panel.hidden);
    assert!(panel.cursor.is_some());
}

#[test]
fn modal_text_input_cursor_sits_on_the_prompt_row() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    let _ = tui.render_panel(80, 24);
    tui.show_modal(vec!["Delete file? [y/N] ".to_owned()], Some(20));
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.rows.len(), 2, "prompt row and model row");
    assert_eq!(
        layout.cursor,
        Some((0, 20)),
        "the cursor belongs on the prompt row, not the model row"
    );
    assert!(!layout.hidden);
    let panel = tui.drawn.as_ref().unwrap();
    assert_eq!(panel.cursor, Some((0, 20)));
    assert_eq!(panel.top, 22);

    tui.show_modal(
        vec![
            "Choose".to_owned(),
            "1. one".to_owned(),
            "2. two".to_owned(),
        ],
        Some(4),
    );
    let layout = tui.frame_layout(80, 24);
    assert_eq!(layout.cursor, Some((2, 4)));
    assert_eq!(layout.rows.len(), 4);
    tui.close_modal();
}

#[test]
fn overlay_and_modal_keep_the_transcript_cursor() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    tui.record_text("> first");
    tui.transcript_pos = (1, 0);
    tui.transcript_rows = 1;
    let _ = tui.render_panel(80, 24);
    type_text(&mut tui, "/");
    let frame = tui.render_panel(80, 24);
    assert!(frame.contains("\x1b[1;16r"), "{frame:?}");
    assert_eq!(tui.transcript_pos, (1, 0), "the overlay must not move it");
    assert_eq!(tui.transcript_rows, 1);
    tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
    let frame = tui.render_panel(80, 24);
    assert!(frame.contains("\x1b[1;22r"), "{frame:?}");
    assert_eq!(
        tui.transcript_pos,
        (1, 0),
        "closing the overlay must not move it"
    );
    assert_eq!(tui.transcript_rows, 1);
    let out = tui.emit_transcript("> hi\n", 80, tui.region_top);
    assert!(
        out.starts_with("\x1b[2;1H"),
        "the next line continues right below the transcript: {out:?}"
    );
    assert_eq!(tui.transcript_pos, (2, 0));

    tui.show_modal(vec!["Confirm?".to_owned(), "1. yes".to_owned()], None);
    assert_eq!(tui.transcript_pos, (2, 0));
    assert_eq!(tui.region_top, 21);
    tui.close_modal();
    assert_eq!(tui.transcript_pos, (2, 0));
    assert_eq!(tui.transcript_rows, 2);
    assert_eq!(tui.region_top, 22);
}

#[test]
fn overlay_scrolls_the_transcript_up_instead_of_erasing_it() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    let _ = tui.render_panel(80, 24);
    let lines: String = (0..30).map(|index| format!("line{index}\n")).collect();
    let _ = tui.emit_transcript(&lines, 80, 22);
    assert_eq!(tui.transcript_pos, (21, 0));
    assert_eq!(tui.transcript_rows, 21);
    type_text(&mut tui, "/");
    let frame = tui.render_panel(80, 24);
    assert!(
        frame.contains("\x1b[22;1H"),
        "the old region scrolls up before shrinking: {frame:?}"
    );
    assert_eq!(frame.matches("\r\n").count(), 6, "{frame:?}");
    assert!(frame.contains("\x1b[1;16r"), "{frame:?}");
    assert_eq!(tui.transcript_pos, (15, 0));
    assert_eq!(tui.transcript_rows, 15);
    tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
    let frame = tui.render_panel(80, 24);
    assert!(frame.contains("\x1b[1;22r"), "{frame:?}");
    assert_eq!(tui.transcript_pos, (15, 0));
    assert_eq!(tui.transcript_rows, 15);
    let out = tui.emit_transcript("> next\n", 80, tui.region_top);
    assert!(
        out.starts_with("\x1b[16;1H"),
        "the transcript continues at the next row: {out:?}"
    );
}

#[test]
fn leaving_the_tui_prints_the_shell_prompt_below_the_transcript() {
    let mut tui = Tui::new();
    tui.size = Some((80, 24));
    tui.status = "agent 0.8.0 · p/m · exec".to_owned();
    tui.record_text("> hello");
    tui.transcript_pos = (1, 0);
    tui.transcript_rows = 1;
    let _ = tui.render_panel(80, 24);
    let sequence = tui.leave_sequence();
    assert!(sequence.contains("\x1b[23;1H\x1b[J"), "{sequence:?}");
    assert!(
        sequence.contains("\x1b[r\x1b[2;1H\x1b[?25h\r\n"),
        "reset margins, reposition, then newline: {sequence:?}"
    );
    assert_eq!(tui.drawn, None);
}

#[test]
fn degenerate_width_and_height_keep_rows_and_cursor_inside_the_block() {
    let mut tui = Tui::new();
    tui.input = "日".to_owned();
    tui.cursor = 1;
    for width in 0..4 {
        let layout = tui.frame_layout(width, 24);
        for row in &layout.rows {
            let used: usize = strip_ansi(row).chars().map(char_width).sum();
            assert!(used <= width.max(1), "width {width}: {row:?}");
        }
    }
    for height in 1..3 {
        let layout = tui.frame_layout(80, height);
        if let Some((row, _)) = layout.cursor {
            assert!(row < layout.rows.len(), "{layout:?}");
        }
        if height == 2 {
            assert_eq!(
                layout.rows.len(),
                2,
                "the input row and the model row both fit at height 2: {layout:?}"
            );
            assert!(layout.cursor.is_some(), "the input cursor stays visible");
        }
    }
}

#[test]
fn a_tab_that_wraps_does_not_add_a_second_tab_stop() {
    let mut tui = Tui::new();
    tui.transcript_pos = (0, 8);
    let sequence = tui.emit_transcript("\t", 10, 10);
    assert_eq!(sequence.matches(' ').count(), 8, "{sequence:?}");
    assert_eq!(sequence.matches("\r\n\x1b[K").count(), 1, "{sequence:?}");
    assert_eq!(tui.transcript_pos, (1, 6));
    assert!(!tui.pending_wrap);
}

#[test]
fn enter_sends_while_the_completion_list_is_open() {
    let mut tui = Tui::new();
    tui.providers = vec!["openai".to_owned(), "starimg".to_owned()];
    type_text(&mut tui, "/model");
    assert!(tui.completion().is_some());
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("/model".to_owned()));
    assert!(tui.completion().is_none());

    type_text(&mut tui, "/model ");
    assert_eq!(tui.completion().unwrap().items.len(), 2);
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("/model ".to_owned()));
}

#[test]
fn chooser_highlights_search_matches() {
    let mut tui = Tui::new();
    tui.theme.accent = Some((0, 0, 255));
    let options = vec![
        "123 · a NEEDLE in text".to_owned(),
        "456 · unrelated".to_owned(),
    ];
    let highlights = vec![crate::find_ci_matches(&options[0], "needle"), Vec::new()];
    let lines = tui.chooser_lines(
        "Resume session",
        "Sessions matching `needle`",
        &options,
        1,
        80,
        Some(&highlights),
    );
    let matched = lines.iter().find(|line| line.contains("123 ·")).unwrap();
    assert!(
        matched.contains(&paint_bold("NEEDLE", tui.theme.accent)),
        "{matched}"
    );
    let unrelated = lines.iter().find(|line| line.contains("456 ·")).unwrap();
    assert!(!unrelated.contains("\x1b[1"), "{unrelated}");

    let selected_lines = tui.chooser_lines(
        "Resume session",
        "Choose",
        &options,
        0,
        80,
        Some(&highlights),
    );
    let selected = selected_lines
        .iter()
        .find(|line| line.contains("123 ·"))
        .unwrap();
    assert!(
        selected.starts_with(&paint("▸ 1. ", tui.theme.accent)),
        "{selected}"
    );
}

#[test]
fn picker_filters_case_insensitively_and_keeps_all_on_empty_query() {
    let items = vec![
        PickerItem {
            label: "123 · Auth cleanup".to_owned(),
            filter: "123 Auth cleanup fix login".to_owned(),
        },
        PickerItem {
            label: "456 · Docs".to_owned(),
            filter: "456 Docs write readme".to_owned(),
        },
    ];
    assert_eq!(filter_picker(&items, ""), vec![0, 1]);
    assert_eq!(filter_picker(&items, "  "), vec![0, 1]);
    assert_eq!(filter_picker(&items, "LOGIN"), vec![0]);
    assert_eq!(filter_picker(&items, "docs"), vec![1]);
    assert!(filter_picker(&items, "missing").is_empty());
}

#[test]
fn picker_keys_map_typing_navigation_and_cancel() {
    assert_eq!(
        picker_action(&key(KeyCode::Char('a'), KeyModifiers::NONE)),
        PickerAction::Char('a')
    );
    assert_eq!(
        picker_action(&key(KeyCode::Backspace, KeyModifiers::NONE)),
        PickerAction::Backspace
    );
    assert_eq!(
        picker_action(&key(KeyCode::Char('u'), KeyModifiers::CONTROL)),
        PickerAction::Clear
    );
    assert_eq!(
        picker_action(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        PickerAction::Cancel
    );
    assert_eq!(
        picker_action(&key(KeyCode::Esc, KeyModifiers::NONE)),
        PickerAction::Cancel
    );
    assert_eq!(
        picker_action(&key(KeyCode::Enter, KeyModifiers::NONE)),
        PickerAction::Confirm
    );
    assert_eq!(
        picker_action(&key(KeyCode::Up, KeyModifiers::NONE)),
        PickerAction::Up
    );
    assert_eq!(
        picker_action(&key(KeyCode::Down, KeyModifiers::NONE)),
        PickerAction::Down
    );
    assert_eq!(
        picker_action(&key(KeyCode::PageUp, KeyModifiers::NONE)),
        PickerAction::PageUp
    );
    assert_eq!(
        picker_action(&key(KeyCode::PageDown, KeyModifiers::NONE)),
        PickerAction::PageDown
    );
    assert_eq!(
        picker_action(&key(KeyCode::Char('a'), KeyModifiers::CONTROL)),
        PickerAction::None
    );
    assert_eq!(
        picker_action(&key(KeyCode::Char('г'), KeyModifiers::CONTROL)),
        PickerAction::Clear
    );
    assert_eq!(
        picker_action(&key(KeyCode::Char('с'), KeyModifiers::CONTROL)),
        PickerAction::Cancel
    );
    assert_eq!(
        picker_action(&key(KeyCode::Tab, KeyModifiers::NONE)),
        PickerAction::None
    );
}

#[test]
fn picker_state_moves_wraps_clamps_and_refilters() {
    let items: Vec<PickerItem> = (0..12)
        .map(|i| PickerItem {
            label: format!("{i} · session {i}"),
            filter: format!("{i} session {i}"),
        })
        .collect();
    let mut state = PickerState::new("Sessions", "", &items, "");
    assert_eq!(state.apply(PickerAction::Up), PickerOutcome::Continue);
    assert_eq!(state.selected, 11);
    state.apply(PickerAction::Down);
    assert_eq!(state.selected, 0);
    for _ in 0..11 {
        state.apply(PickerAction::Down);
    }
    assert_eq!(state.selected, 11);
    state.apply(PickerAction::PageUp);
    assert_eq!(state.selected, 1);
    state.apply(PickerAction::PageDown);
    assert_eq!(state.selected, 11);

    state.apply(PickerAction::Backspace);
    assert_eq!(
        state.selected, 11,
        "empty backspace must not move selection"
    );
    state.apply(PickerAction::Clear);
    assert_eq!(state.selected, 11, "empty clear must not move selection");

    for ch in "session 1".chars() {
        state.apply(PickerAction::Char(ch));
    }
    assert_eq!(state.query, "session 1");
    assert_eq!(state.selected, 0);
    assert_eq!(state.filtered, vec![1, 10, 11]);
    state.selected = 2;
    assert_eq!(
        state.apply(PickerAction::Confirm),
        PickerOutcome::Selected(11)
    );
    state.apply(PickerAction::Backspace);
    assert_eq!(state.query, "session ");
    assert_eq!(state.selected, 0);
    assert_eq!(state.filtered.len(), 12);

    state.query = "zzz".to_owned();
    state.refilter();
    assert!(state.filtered.is_empty());
    assert_eq!(state.apply(PickerAction::Confirm), PickerOutcome::Continue);
    assert_eq!(state.apply(PickerAction::Up), PickerOutcome::Continue);
    assert_eq!(state.selected, 0);
    assert_eq!(state.apply(PickerAction::Cancel), PickerOutcome::Cancelled);
}

#[test]
fn picker_lines_show_filter_selection_highlight_and_window() {
    let mut tui = Tui::new();
    tui.theme.accent = Some((0, 0, 255));
    let items: Vec<PickerItem> = (0..15)
        .map(|i| PickerItem {
            label: format!("{i} · session {i}"),
            filter: format!("{i} session {i}"),
        })
        .collect();

    let mut state = PickerState::new("Sessions", "type to filter", &items, "");
    let lines = tui.picker_lines(&state, 80);
    assert!(lines.iter().any(|line| line.contains("Sessions")));
    assert!(lines.iter().any(|line| line.contains("filter: ")));
    let first = lines
        .iter()
        .find(|line| line.contains("0 · session 0"))
        .unwrap();
    assert!(first.starts_with(&paint("▸ ", tui.theme.accent)));
    assert!(lines.iter().any(|line| line.contains("… 5 below")));
    assert!(!lines.iter().any(|line| line.contains("14 · session 14")));

    state.selected = 12;
    let lines = tui.picker_lines(&state, 80);
    assert!(lines.iter().any(|line| line.contains("… 3 above")));
    assert!(lines.iter().any(|line| line.contains("… 2 below")));
    let selected = lines
        .iter()
        .find(|line| line.contains("12 · session 12"))
        .unwrap();
    assert!(selected.starts_with(&paint("▸ ", tui.theme.accent)));

    let mut state = PickerState::new("Sessions", "", &items, "SESSION 1");
    assert_eq!(state.filtered, vec![1, 10, 11, 12, 13, 14]);
    state.selected = 5;
    let lines = tui.picker_lines(&state, 80);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("filter: ") && line.contains("SESSION 1"))
    );
    let highlighted = lines.iter().find(|line| line.contains("10 · ")).unwrap();
    assert!(
        highlighted.contains(&paint_bold("session 1", tui.theme.accent)),
        "{highlighted}"
    );

    let state = PickerState::new("Sessions", "", &items, "zzz");
    let lines = tui.picker_lines(&state, 80);
    assert!(lines.iter().any(|line| line.contains("no matches")));
}

#[test]
fn chooser_key_actions_map_arrows_enter_esc_and_digits() {
    assert_eq!(choose_action(KeyCode::Up, 0, 3), ChooseAction::Up);
    assert_eq!(choose_action(KeyCode::Down, 0, 3), ChooseAction::Down);
    assert_eq!(choose_action(KeyCode::Enter, 0, 3), ChooseAction::Confirm);
    assert_eq!(choose_action(KeyCode::Esc, 0, 3), ChooseAction::Cancel);
    assert_eq!(
        choose_action(KeyCode::Char('2'), 0, 3),
        ChooseAction::Select(1)
    );
    assert_eq!(choose_action(KeyCode::Char('9'), 0, 3), ChooseAction::None);
    assert_eq!(choose_action(KeyCode::Char('x'), 0, 3), ChooseAction::None);
    assert_eq!(choose_action(KeyCode::Enter, 0, 0), ChooseAction::None);
}

#[test]
fn placeholder_is_drawn_only_for_empty_input() {
    let mut tui = Tui::new();
    let draw = panel_text(&tui, 80, 24);
    assert!(draw.contains("Enter send"), "{draw}");
    type_text(&mut tui, "x");
    let draw = panel_text(&tui, 80, 24);
    assert!(!draw.contains("Enter send"), "{draw}");
}

#[test]
fn input_hint_replaces_the_placeholder_until_submit() {
    let mut tui = Tui::new();
    tui.set_input_hint("Describe what to add to the plan");
    let draw = panel_text(&tui, 80, 24);
    assert!(draw.contains("Describe what to add to the plan"), "{draw}");
    assert!(!draw.contains("Enter send"), "{draw}");
    type_text(&mut tui, "add tests");
    let draw = panel_text(&tui, 80, 24);
    assert!(!draw.contains("Describe what to add to the plan"), "{draw}");
    tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let draw = panel_text(&tui, 80, 24);
    assert!(draw.contains("Enter send"), "{draw}");
    assert!(tui.input_hint.is_none());
}

#[test]
fn paste_sanitizes_control_sequences_and_newlines() {
    assert_eq!(
        sanitize_paste("a\r\nb\rc\x1b[31mred\x1b[0m\x07\tz\n"),
        "a\nb\ncred    z\n"
    );
    assert_eq!(
        sanitize_paste("  keep\n\nindent\n\n"),
        "  keep\n\nindent\n\n"
    );
    assert_eq!(sanitize_paste("\x1b]0;title\x07tail"), "tail");
    assert_eq!(sanitize_paste("\x1b]0;title\nbody\x07tail"), "\nbodytail");
    assert_eq!(sanitize_paste("line1\x1b\nline2"), "line1\nline2");
    assert_eq!(sanitize_paste("a\x1b[31\nhello"), "a\nhello");
    assert_eq!(sanitize_paste("a\x1bPpayload\nb"), "a\nb");
    assert_eq!(sanitize_paste("a\x1b_payload\x1b\\b"), "ab");
    assert_eq!(sanitize_paste("a\u{009b}31mb"), "ab");
    assert_eq!(sanitize_paste("a\u{009d}0;t\u{009c}b"), "ab");
}

#[test]
fn small_single_line_paste_inserts_inline_at_the_cursor() {
    let mut tui = Tui::new();
    tui.paste("\x1b[31m\x07\r\n");
    assert_eq!(tui.input, "");
    tui.paste("hello world");
    assert_eq!(tui.input, "hello world");
    tui.cursor = 5;
    tui.paste(" there");
    assert_eq!(tui.input, "hello there world");
    assert_eq!(tui.cursor, 11);
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("hello there world".to_owned()));
}

#[test]
fn paste_with_a_trailing_newline_becomes_a_block() {
    let mut tui = Tui::new();
    tui.paste("hello world\n");
    let draw = panel_text(&tui, 80, 24);
    assert!(draw.contains("[paste #1: 2 lines, 12 chars]"), "{draw}");
    assert_eq!(tui.expanded_input(), "hello world\n");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::ConfirmPaste {
            text: "hello world\n".to_owned(),
            summary: "2 lines, 12 chars".to_owned(),
        }
    );
}

#[test]
fn queued_key_burst_with_newlines_is_one_paste() {
    let rest = vec![
        key(KeyCode::Char('b'), KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::CONTROL),
        key(KeyCode::Char('c'), KeyModifiers::NONE),
    ];
    let mut iter = rest.into_iter();
    let input = key_input(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut || {
        iter.next()
    });
    assert_eq!(input, vec![KeyInput::Paste("ab\nc".to_owned())]);

    let input = key_input(key(KeyCode::Enter, KeyModifiers::NONE), &mut || None);
    assert_eq!(
        input,
        vec![KeyInput::Key(key(KeyCode::Enter, KeyModifiers::NONE))]
    );

    let mut iter = vec![key(KeyCode::Enter, KeyModifiers::NONE)].into_iter();
    let input = key_input(key(KeyCode::Enter, KeyModifiers::NONE), &mut || iter.next());
    assert_eq!(input, vec![KeyInput::Paste("\n\n".to_owned())]);
    let mut tui = Tui::new();
    if let [KeyInput::Paste(text)] = input.as_slice() {
        tui.paste(text);
    }
    assert_eq!(tui.input, "");
}

#[test]
fn key_burst_with_non_text_keys_replays_every_key() {
    let left = key(KeyCode::Left, KeyModifiers::NONE);
    let backspace = key(KeyCode::Backspace, KeyModifiers::NONE);
    let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let batch = vec![
        key(KeyCode::Char('b'), KeyModifiers::NONE),
        left,
        backspace,
        ctrl_c,
    ];
    let mut iter = batch.clone().into_iter();
    let input = key_input(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut || {
        iter.next()
    });
    assert_eq!(
        input,
        vec![
            KeyInput::Paste("ab".to_owned()),
            KeyInput::Key(left),
            KeyInput::Key(backspace),
            KeyInput::Key(ctrl_c),
        ]
    );

    let mut iter = vec![key(KeyCode::Left, KeyModifiers::NONE)].into_iter();
    let input = key_input(key(KeyCode::Left, KeyModifiers::NONE), &mut || iter.next());
    assert_eq!(
        input,
        vec![
            KeyInput::Key(key(KeyCode::Left, KeyModifiers::NONE)),
            KeyInput::Key(key(KeyCode::Left, KeyModifiers::NONE)),
        ]
    );
}

#[test]
fn paste_burst_without_newlines_stays_inline_and_submits() {
    let mut iter = vec![key(KeyCode::Char('i'), KeyModifiers::NONE)].into_iter();
    let input = key_input(key(KeyCode::Char('h'), KeyModifiers::NONE), &mut || {
        iter.next()
    });
    let mut tui = Tui::new();
    for input in input {
        match input {
            KeyInput::Paste(text) => tui.paste(&text),
            KeyInput::Key(key) => {
                tui.handle_key(key);
            }
        }
    }
    assert_eq!(tui.input, "hi");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("hi".to_owned()));
}

#[test]
fn lone_pasted_newline_is_never_a_submit() {
    let inputs = key_input(key(KeyCode::Enter, KeyModifiers::CONTROL), &mut || None);
    assert_eq!(inputs, vec![KeyInput::Paste("\n".to_owned())]);
    let mut tui = Tui::new();
    type_text(&mut tui, "draft");
    for input in inputs {
        if let KeyInput::Paste(text) = input {
            tui.paste(&text);
        }
    }
    assert_eq!(tui.input, "draft");
    assert!(tui.paste_blocks.is_empty());
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL));
    assert_eq!(action, InputAction::None);
    assert_eq!(tui.input, "draft");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("draft".to_owned()));
}

#[test]
fn mixed_batch_keeps_pasted_newlines_inside_paste_text() {
    let batch = vec![
        key(KeyCode::Char('b'), KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::CONTROL),
        key(KeyCode::Char('c'), KeyModifiers::NONE),
        key(KeyCode::Backspace, KeyModifiers::NONE),
    ];
    let mut iter = batch.into_iter();
    let inputs = key_input(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut || {
        iter.next()
    });
    assert_eq!(
        inputs,
        vec![
            KeyInput::Paste("ab\nc".to_owned()),
            KeyInput::Key(key(KeyCode::Backspace, KeyModifiers::NONE)),
        ]
    );
    let mut tui = Tui::new();
    let mut submitted = false;
    for input in inputs {
        match input {
            KeyInput::Paste(text) => tui.paste(&text),
            KeyInput::Key(key) => {
                if matches!(tui.handle_key(key), InputAction::Submit(_)) {
                    submitted = true;
                }
            }
        }
    }
    assert!(!submitted);
    assert_eq!(tui.input, "");
    assert!(tui.paste_blocks.is_empty());
}

#[test]
fn paste_continuation_merges_chunks_and_stops_at_a_typed_key() {
    let events = vec![
        Event::Key(key(KeyCode::Char('c'), KeyModifiers::NONE)),
        Event::Key(key(KeyCode::Enter, KeyModifiers::CONTROL)),
        Event::Key(key(KeyCode::Char('d'), KeyModifiers::NONE)),
        Event::Key(key(KeyCode::Enter, KeyModifiers::NONE)),
        Event::Key(key(KeyCode::Char('x'), KeyModifiers::NONE)),
    ];
    let mut iter = events.into_iter();
    let (text, deferred) = collect_paste("a\nb".to_owned(), Duration::from_millis(120), |_| {
        iter.next()
    });
    assert_eq!(text, "a\nbc\nd");
    assert_eq!(deferred.len(), 1);
    assert!(matches!(
        &deferred[0],
        Event::Key(k) if k.code == KeyCode::Enter && k.modifiers == KeyModifiers::NONE
    ));
    assert!(matches!(
        iter.next(),
        Some(Event::Key(k)) if k.code == KeyCode::Char('x')
    ));

    let events: Vec<Event> = (0..200)
        .map(|_| Event::Key(key(KeyCode::Char('y'), KeyModifiers::NONE)))
        .collect();
    let mut iter = events.into_iter();
    let (merged, deferred) =
        collect_paste("x".repeat(400), Duration::from_millis(120), |_| iter.next());
    assert_eq!(merged.chars().count(), 600);
    assert!(deferred.is_empty());
    let mut tui = Tui::new();
    tui.paste(&merged);
    let draw = panel_text(&tui, 80, 24);
    assert!(draw.contains("[paste #1: 1 line, 600 chars]"), "{draw}");
}

#[test]
fn chooser_ignores_pasted_keys_and_repeat_enter() {
    let enter = key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(!chooser_key_ignored(&enter, Duration::from_millis(500), 1));
    assert!(chooser_key_ignored(&enter, Duration::from_millis(10), 1));
    assert!(chooser_key_ignored(
        &key(KeyCode::Enter, KeyModifiers::CONTROL),
        Duration::from_millis(500),
        1
    ));
    let mut repeat = enter;
    repeat.kind = KeyEventKind::Repeat;
    assert!(chooser_key_ignored(&repeat, Duration::from_millis(500), 1));
    assert!(chooser_key_ignored(
        &key(KeyCode::Char('1'), KeyModifiers::NONE),
        Duration::from_millis(500),
        2
    ));
    assert!(!chooser_key_ignored(
        &key(KeyCode::Char('1'), KeyModifiers::NONE),
        Duration::from_millis(500),
        1
    ));
}

#[test]
fn multiline_paste_becomes_a_block_and_needs_confirmation() {
    let mut tui = Tui::new();
    tui.paste("first\nsecond");
    let draw = panel_text(&tui, 80, 24);
    assert!(draw.contains("[paste #1: 2 lines, 12 chars]"), "{draw}");
    assert!(!draw.contains("second"), "{draw}");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::ConfirmPaste {
            text: "first\nsecond".to_owned(),
            summary: "2 lines, 12 chars".to_owned(),
        }
    );
    assert_eq!(tui.expanded_input(), "first\nsecond");
    let action = tui.finish_submit("first\nsecond".to_owned());
    assert_eq!(action, InputAction::Submit("first\nsecond".to_owned()));
    assert!(tui.input.is_empty());
    assert!(tui.paste_blocks.is_empty());
    assert_eq!(
        tui.history.last().map(String::as_str),
        Some("first\nsecond")
    );
}

#[test]
fn large_single_line_paste_becomes_a_block() {
    let mut tui = Tui::new();
    tui.paste(&"x".repeat(500));
    assert_eq!(tui.input, "x".repeat(500));
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(action, InputAction::Submit(text) if text.len() == 500));

    let mut tui = Tui::new();
    let big = "x".repeat(501);
    tui.paste(&big);
    assert!(panel_text(&tui, 80, 24).contains("[paste #1: 1 line, 501 chars]"));
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::ConfirmPaste {
            text: big,
            summary: "1 line, 501 chars".to_owned(),
        }
    );
}

#[test]
fn paste_blocks_expand_around_typed_text_and_stay_distinct() {
    let mut tui = Tui::new();
    type_text(&mut tui, "see ");
    tui.paste("a\nb");
    type_text(&mut tui, " and ");
    tui.paste("c\nd");
    let draw = panel_text(&tui, 80, 24);
    assert!(
        draw.contains("see [paste #1: 2 lines, 3 chars] and [paste #2: 2 lines, 3 chars]"),
        "{draw}"
    );
    assert_eq!(tui.expanded_input(), "see a\nb and c\nd");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::ConfirmPaste {
            text: "see a\nb and c\nd".to_owned(),
            summary: "2 pastes, 4 lines, 6 chars".to_owned(),
        }
    );
}

#[test]
fn history_literal_token_text_is_not_expanded() {
    let mut tui = Tui::new();
    tui.history.push("[paste #1: 2 lines, 3 chars]".to_owned());
    tui.paste("a\nb");
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.input, "[paste #1: 2 lines, 3 chars]");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::Submit("[paste #1: 2 lines, 3 chars]".to_owned())
    );
}

#[test]
fn history_navigation_keeps_paste_blocks_for_the_stashed_draft() {
    let mut tui = Tui::new();
    tui.history.push("older".to_owned());
    tui.paste("a\nb");
    tui.handle_key(key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(tui.input, "older");
    tui.paste("c\nd");
    tui.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(tui.expanded_input(), "a\nb");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::ConfirmPaste {
            text: "a\nb".to_owned(),
            summary: "2 lines, 3 chars".to_owned(),
        }
    );
}

#[test]
fn editing_a_paste_block_is_atomic() {
    let mut tui = Tui::new();
    tui.paste("one\ntwo");
    assert!(panel_text(&tui, 80, 24).contains("[paste #1: 2 lines, 7 chars]"));
    tui.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE));
    assert!(tui.input.is_empty());
    let draw = panel_text(&tui, 80, 24);
    assert!(!draw.contains("[paste"), "{draw}");
    type_text(&mut tui, "plain");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("plain".to_owned()));

    let mut tui = Tui::new();
    type_text(&mut tui, "a ");
    tui.paste("one\ntwo");
    tui.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(tui.input, "a ");
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, InputAction::Submit("a ".to_owned()));

    let mut tui = Tui::new();
    tui.paste("one\ntwo");
    tui.cursor = 0;
    tui.handle_key(key(KeyCode::Delete, KeyModifiers::NONE));
    assert!(tui.input.is_empty());

    tui.paste("one\ntwo");
    tui.handle_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(tui.input.is_empty());
    assert!(tui.paste_blocks.is_empty());
}

#[test]
fn typing_around_a_paste_block_keeps_it_expandable() {
    let mut tui = Tui::new();
    type_text(&mut tui, "before ");
    tui.paste("one\ntwo");
    type_text(&mut tui, " after");
    let draw = panel_text(&tui, 80, 24);
    assert!(
        draw.contains("before [paste #1: 2 lines, 7 chars] after"),
        "{draw}"
    );
    let layout = tui.frame_layout(80, 24);
    let label_width = "[paste #1: 2 lines, 7 chars]".chars().count();
    assert_eq!(
        layout.cursor.unwrap().1,
        2 + "before ".len() + label_width + " after".len()
    );
    let action = tui.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        action,
        InputAction::ConfirmPaste {
            text: "before one\ntwo after".to_owned(),
            summary: "2 lines, 7 chars".to_owned(),
        }
    );
}

#[test]
fn inline_paste_containing_a_block_marker_becomes_a_block() {
    let mut tui = Tui::new();
    tui.paste("one\ntwo");
    let marker = tui.paste_blocks[0].marker;
    tui.paste(&format!("x{marker}y"));
    let draw = panel_text(&tui, 80, 24);
    assert!(
        draw.contains("[paste #1: 2 lines, 7 chars][paste #2: 1 line, 3 chars]"),
        "{draw}"
    );
    assert_eq!(tui.expanded_input(), format!("one\ntwox{marker}y"));
    tui.handle_key(key(KeyCode::Char(marker), KeyModifiers::NONE));
    assert_eq!(tui.expanded_input(), format!("one\ntwox{marker}y{marker}"));
    assert_eq!(tui.paste_blocks.len(), 3);
}
