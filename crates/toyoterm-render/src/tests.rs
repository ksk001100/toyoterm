use super::*;
use toyoterm_terminal::{AlacrittyTerminalBackend, SelectionSpan, TerminalBackend};

#[test]
fn inactive_window_tint_covers_surface_and_disappears_on_focus() {
    let vertices = inactive_window_vertices(800, 600, false);
    assert_eq!(vertices.len(), 6);
    assert_eq!(vertices[0].position, [-1.0, 1.0]);
    assert_eq!(vertices[2].position, [1.0, -1.0]);
    assert!(inactive_window_vertices(800, 600, true).is_empty());
    assert!(inactive_window_vertices(0, 600, false).is_empty());
}

#[test]
fn unicode_and_ligature_shaping_preserves_grid_selection_and_cursor() {
    let mut fonts = configured_font_system(&[]);
    let style = RenderStyle::default();
    let colors = test_terminal_colors(style.foreground, style.background, style.ansi);
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };
    for text in [
        "fi",
        "fl",
        "ffi",
        "->",
        "=>",
        "==",
        "===",
        "!=",
        "!==",
        "A界e\u{301}😀Z",
        "👍🏻🇯🇵👨‍👩‍👧‍👦",
        "\u{e0b0}\u{f120}",
    ] {
        let mut terminal = AlacrittyTerminalBackend::new(80, 4);
        terminal.advance(text.as_bytes());
        let cursor = terminal.cursor();
        terminal.start_selection(0, 0, toyoterm_terminal::SelectionKind::Simple);
        terminal.update_selection(cursor.column - 1, 0);
        let snapshot = terminal.snapshot();
        let before = snapshot.clone();
        for (row, cells) in terminal_cell_runs(&snapshot) {
            let mut buffer = Buffer::new(&mut fonts, Metrics::new(14.0, 18.0));
            update_terminal_cell_buffer(
                &mut buffer,
                &mut fonts,
                cells,
                layout,
                &style,
                CellRenderContext {
                    row,
                    selection: &snapshot.selection,
                    colors: &colors,
                },
            );
            let run = buffer.layout_runs().next().expect("shaped run");
            assert!(!run.glyphs.is_empty(), "{text:?}");
            assert_eq!(
                run.glyphs[0].x, 0.0,
                "run starts at its explicit grid origin"
            );
            for glyph in run.glyphs {
                assert!(glyph.x.is_finite() && glyph.y.is_finite());
            }
            if cells.iter().any(|cell| !cell.text.is_ascii()) {
                assert_eq!(cells.len(), 1, "fallback and combining text are isolated");
            }
        }
        assert_eq!(snapshot.cells, before.cells);
        assert_eq!(terminal.cursor(), cursor);
        assert_eq!(
            pane_cursor_x(cursor, layout.cell_width),
            f32::from(cursor.column) * 9.0
        );
        assert_eq!(
            selection_highlight_rects(&snapshot, PaneRect::new(0, 0, 800, 100), layout),
            [PaneRect::new(0, 0, u32::from(cursor.column) * 9, 18)]
        );
        assert_eq!(terminal.selected_text().as_deref(), Some(text));
    }
}

#[test]
fn unicode_cursor_shapes_span_the_occupied_rectangle() {
    for text in ["A", "界", "e\u{301}", "a\u{308}", "😀"] {
        for sized in [false, true] {
            let mut terminal = AlacrittyTerminalBackend::new(40, 4);
            let input = if sized {
                format!("\x1b]66;s=2;{text}\x07")
            } else {
                text.to_owned()
            };
            terminal.advance(input.as_bytes());
            let snapshot = terminal.snapshot();
            let cell = &snapshot.cells[0][0];
            let rows = cell.text_size.map_or(1, |size| usize::from(size.rows));
            let columns = usize::from(cell.width);
            for shape in [
                CursorShape::Block,
                CursorShape::Beam,
                CursorShape::Underline,
            ] {
                let cursor = CursorState {
                    column: 0,
                    row: 0,
                    visible: true,
                    shape,
                };
                let glyph = cursor_glyph(shape, columns, rows);
                assert_eq!(glyph.split('\n').count(), rows);
                let expected = match shape {
                    CursorShape::Block => "█".repeat(columns),
                    CursorShape::Beam => "▏".into(),
                    CursorShape::Underline => "▁".repeat(columns),
                };
                assert_eq!(glyph.split('\n').next_back().unwrap(), expected);
                assert_eq!(
                    cursor_text_cell(&snapshot, cursor).map(|c| c.text.as_str()),
                    (shape == CursorShape::Block).then_some(text)
                );
                if sized {
                    let interior = CursorState {
                        column: u16::from(cell.width) - 1,
                        row: 1,
                        ..cursor
                    };
                    assert_eq!(cursor_text_block(&snapshot, interior).unwrap().1, cell);
                }
            }
        }
    }
}

fn test_terminal_colors(
    foreground: [u8; 3],
    background: [u8; 3],
    ansi: [[u8; 3]; 16],
) -> TerminalColors {
    TerminalColors {
        foreground,
        bold: foreground,
        background,
        cursor: foreground,
        ansi,
        link: None,
        cursor_foreground: None,
        underline: None,
        selection_background: None,
        selection_foreground: None,
        selection_background_dynamic: false,
        selection_foreground_dynamic: false,
        visual_bell: None,
        transparent_backgrounds: [None; 7],
        special: Default::default(),
    }
}

#[test]
#[cfg(target_os = "macos")]
fn macos_renderer_initializes_only_metal() {
    assert_eq!(
        renderer_instance_descriptor().backends,
        wgpu::Backends::METAL
    );
}

#[test]
#[cfg(target_os = "windows")]
fn windows_descriptor_heap_budget_preserves_other_device_limits() {
    let limits = renderer_device_limits();
    let defaults = wgpu::Limits::default();
    assert_eq!(limits.max_non_sampler_bindings, 65_536);
    assert!(limits.max_non_sampler_bindings < defaults.max_non_sampler_bindings);
    assert_eq!(
        wgpu::Limits {
            max_non_sampler_bindings: defaults.max_non_sampler_bindings,
            ..limits
        },
        defaults
    );
}

#[test]
#[cfg(target_os = "windows")]
fn windows_presentation_uses_direct_composition_and_premultiplied_alpha() {
    let descriptor = renderer_instance_descriptor();
    assert_eq!(descriptor.backends, wgpu::Backends::DX12);
    assert_eq!(
        descriptor.backend_options.dx12.presentation_system,
        wgpu::Dx12SwapchainKind::DxgiFromVisual
    );
    let supported = [
        CompositeAlphaMode::Opaque,
        CompositeAlphaMode::PostMultiplied,
        CompositeAlphaMode::PreMultiplied,
    ];
    for opacity in [1.0, 0.9, 0.5, 0.0, 0.8, 1.0] {
        let mode = preferred_alpha_mode(&supported, opacity);
        assert_eq!(mode, CompositeAlphaMode::PreMultiplied);
        let style = RenderStyle {
            background: [255, 128, 64],
            opacity,
            ..RenderStyle::default()
        };
        let clear = clear_color(&style, mode);
        assert_eq!(clear.a, f64::from(opacity));
        assert_eq!(clear.r, clear.a);
        assert!(clear.g <= clear.a && clear.b <= clear.a);
    }
}

#[test]
fn window_bar_groups_widgets_by_alignment_in_registration_order() {
    let items = [
        StatusBarRenderItem {
            alignment: StatusBarAlignment::Right,
            text: "clock",
        },
        StatusBarRenderItem {
            alignment: StatusBarAlignment::Left,
            text: "cwd",
        },
        StatusBarRenderItem {
            alignment: StatusBarAlignment::Left,
            text: "branch",
        },
    ];

    assert_eq!(
        status_bar_section_text(&items, StatusBarAlignment::Left),
        "cwd branch"
    );
    assert_eq!(
        status_bar_section_text(&items, StatusBarAlignment::Center),
        ""
    );
    assert_eq!(
        status_bar_section_text(&items, StatusBarAlignment::Right),
        "clock"
    );
}

#[test]
fn render_plan_matches_snapshot() {
    let pane = PaneRect::new(10, 20, 320, 180);
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 4.0,
        vertical_padding: 6.0,
    };
    let placement = pane_text_placement(
        pane,
        layout,
        CursorState {
            column: 3,
            row: 2,
            visible: true,
            shape: CursorShape::Beam,
        },
        27.0,
    );
    let style = RenderStyle {
        background: [32, 64, 128],
        opacity: 0.5,
        ..RenderStyle::default()
    };
    let background = clear_color(&style, CompositeAlphaMode::PreMultiplied);
    let terminal = TerminalSnapshot {
        images: Vec::new(),
        columns: 8,
        rows: 3,
        lines: vec!["alpha".into(), "beta".into(), "gamma".into()],
        cells: Vec::new(),
        selection: vec![
            SelectionSpan {
                row: 0,
                start_column: 2,
                end_column: 4,
            },
            SelectionSpan {
                row: 1,
                start_column: 0,
                end_column: 1,
            },
        ],
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let selection_rects = selection_highlight_rects(&terminal, pane, layout);
    let snapshot = format!(
        concat!(
            "background_rgba=({:.6},{:.6},{:.6},{:.6})\n",
            "glyph_origin=({:.1},{:.1})\n",
            "cursor_origin=({:.1},{:.1})\n",
            "clip=({},{},{},{})\n",
            "selection_rects={:?}\n",
            "resize_minimized={:?}\n",
            "resize_restored={:?}\n"
        ),
        background.r,
        background.g,
        background.b,
        background.a,
        placement.text_left,
        placement.text_top,
        placement.cursor_left,
        placement.cursor_top,
        placement.bounds.x,
        placement.bounds.y,
        placement.bounds.width,
        placement.bounds.height,
        selection_rects,
        surface_resize(PhysicalSize::new(0, 180)),
        surface_resize(PhysicalSize::new(640, 360)),
    );
    assert_eq!(snapshot, include_str!("snapshots/render_plan.snap"));
}

#[test]
fn styled_shell_prompt_cursor_stays_on_the_terminal_cell_grid() {
    let mut terminal = AlacrittyTerminalBackend::new(80, 4);
    terminal.advance(
        "\n\x1b[1;36mtoyoterm\x1b[0m \x1b[3;36mmaster\x1b[0m \
             \x1b[36m? \x1b[1m>\x1b[0m "
            .as_bytes(),
    );
    let snapshot = terminal.snapshot();
    let cursor = terminal.cursor();
    let metrics = Metrics::new(14.0, 18.0);
    let mut font_system = configured_font_system(&[]);
    let cell_width = measure_cell_width(&mut font_system, "monospace", 400, 14.0);
    let mut buffer = Buffer::new(&mut font_system, metrics);
    buffer.set_wrap(Wrap::None);
    buffer.set_monospace_width(Some(cell_width));
    let rich_text = terminal_rich_text(
        &snapshot,
        Some(cursor),
        "monospace",
        400,
        &test_terminal_colors([220, 225, 232], [9, 11, 14], default_ansi_palette()),
    );
    let default_attrs = Attrs::new().family(Family::Monospace);
    buffer.set_rich_text(
        rich_text
            .iter()
            .map(|(text, attrs)| (text.as_str(), attrs.clone())),
        &default_attrs,
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(&mut font_system, false);

    assert_eq!(
        pane_cursor_x(cursor, cell_width),
        f32::from(cursor.column) * cell_width,
    );
}

#[test]
fn cursor_ignores_shaped_advances_when_cell_metrics_change() {
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 20,
        rows: 1,
        lines: vec!["iiiiiiii".into()],
        cells: Vec::new(),
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let cursor = CursorState {
        column: 8,
        row: 0,
        visible: true,
        shape: CursorShape::Block,
    };
    let mut font_system = configured_font_system(&[]);
    let mut buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
    buffer.set_text(
        &snapshot.lines.join("\n"),
        &Attrs::new().family(Family::SansSerif),
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(&mut font_system, false);

    for cell_width in [7.25, 9.0, 13.5] {
        assert_eq!(
            pane_cursor_x(cursor, cell_width),
            f32::from(cursor.column) * cell_width,
        );
    }
}

#[test]
fn split_separator_stays_in_the_same_column_with_diagnostic_symbols() {
    let mut font_system = configured_font_system(&[]);
    let cell_width = measure_cell_width(&mut font_system, "monospace", 400, 14.0);
    for text in [
        "plain",
        "󰅚 error",
        "⚠ warning",
        "日本語",
        "→ hint",
        "e\u{301}",
    ] {
        let mut terminal = AlacrittyTerminalBackend::new(80, 2);
        terminal.advance(text.as_bytes());
        terminal.advance("\x1b[1;41H│ right pane".as_bytes());
        let snapshot = terminal.snapshot();
        let layout = TextLayout {
            cell_width,
            font_size: 14.0,
            line_height: 18.0,
            horizontal_padding: 0.0,
            vertical_padding: 0.0,
        };
        let style = RenderStyle::default();
        let mut separator_x = None;
        for (row, cells) in terminal_cell_runs(&snapshot) {
            let mut buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
            update_terminal_cell_buffer(
                &mut buffer,
                &mut font_system,
                cells,
                layout,
                &style,
                CellRenderContext {
                    row,
                    selection: &snapshot.selection,
                    colors: &test_terminal_colors(style.foreground, style.background, style.ansi),
                },
            );
            if cells.iter().any(|cell| cell.column == 40) {
                let glyph = buffer.layout_runs().next().unwrap().glyphs.first().unwrap();
                separator_x = Some(f32::from(cells[0].column) * cell_width + glyph.x);
            }
        }
        let x = separator_x.expect("separator is rendered");
        assert!(
            (x - 40.0 * cell_width).abs() < 0.01,
            "{text:?}: separator x {x}, expected {}",
            40.0 * cell_width
        );
    }
}

#[test]
fn scrolled_cell_runs_keep_wide_and_combining_cells_at_grid_positions() {
    let mut terminal = AlacrittyTerminalBackend::new(80, 4);
    terminal.advance("\x1b[?1049h\x1b[1;3r".as_bytes());
    for (row, text) in [(1, "󰅚 error"), (2, "日本語"), (3, "e\u{301} hint")] {
        terminal.advance(format!("\x1b[{row};1H{text}\x1b[{row};41H│ right").as_bytes());
    }
    let mut font_system = configured_font_system(&[]);
    let layout = TextLayout {
        cell_width: 8.25,
        font_size: 14.0,
        line_height: 18.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };
    let style = RenderStyle::default();
    let mut buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
    for scrolls in 0..3 {
        let snapshot = terminal.snapshot();
        let mut separators = 0;
        for (row, cells) in terminal_cell_runs(&snapshot) {
            update_terminal_cell_buffer(
                &mut buffer,
                &mut font_system,
                cells,
                layout,
                &style,
                CellRenderContext {
                    row,
                    selection: &snapshot.selection,
                    colors: &test_terminal_colors(style.foreground, style.background, style.ansi),
                },
            );
            let run = buffer.layout_runs().next().unwrap();
            assert_eq!(run.line_i, 0, "each run uses its explicit terminal row");
            if cells[0].text == "│" {
                assert_eq!(cells[0].column, 40);
                assert!(row < 3 - scrolls);
                assert_eq!(run.glyphs[0].x, 0.0);
                separators += 1;
            }
            if cells[0].text == "日" {
                assert_eq!(cells.len(), 1);
                assert_eq!(cells[0].width, 2);
            }
            if cells[0].text.starts_with('e') && cells[0].text.contains('\u{301}') {
                assert_eq!(cells.len(), 1, "combining marks stay with the base cell");
            }
        }
        assert_eq!(separators, 3 - scrolls);
        terminal.advance(b"\x1b[1;1H\x1b[M");
    }
}

#[test]
fn cell_run_cache_only_reuses_identical_shaping_inputs() {
    let mut terminal = AlacrittyTerminalBackend::new(20, 2);
    terminal.advance("日本語 and ASCII".as_bytes());
    let snapshot = terminal.snapshot();
    let (row, cells) = terminal_cell_runs(&snapshot)
        .into_iter()
        .next()
        .expect("snapshot has a cell run");

    assert!(cell_run_cache_matches(
        true,
        cells[0].column,
        row,
        cells,
        row,
        cells,
    ));
    assert!(!cell_run_cache_matches(
        false,
        cells[0].column,
        row,
        cells,
        row,
        cells,
    ));

    let mut changed = cells.to_vec();
    changed[0].text = "語".to_owned();
    assert!(!cell_run_cache_matches(
        true,
        cells[0].column,
        row,
        &changed,
        row,
        cells,
    ));
}

#[test]
fn shared_glyph_keys_follow_effective_style_and_preserve_cell_geometry() {
    let style = RenderStyle::default();
    let mut colors = test_terminal_colors(style.foreground, style.background, style.ansi);
    colors.selection_foreground = Some([10, 20, 30]);
    let cell = toyoterm_terminal::TerminalCell {
        text: "界\u{301}".into(),
        width: 2,
        ..Default::default()
    };
    let key = |cell: &toyoterm_terminal::TerminalCell, row, selection: &[SelectionSpan]| {
        shared_cell_key(
            std::slice::from_ref(cell),
            &style,
            &CellRenderContext {
                row,
                selection,
                colors: &colors,
            },
        )
    };
    let original = key(&cell, 0, &[]).unwrap();
    let mut moved = cell.clone();
    moved.column = 9;
    assert_eq!(key(&moved, 3, &[]).unwrap(), original);
    let selected = [SelectionSpan {
        row: 3,
        start_column: 10,
        end_column: 10,
    }];
    assert_ne!(key(&moved, 3, &selected).unwrap(), original);
    assert_eq!(key(&moved, 2, &selected).unwrap(), original);
    moved.attributes.bold = true;
    assert_ne!(key(&moved, 3, &[]).unwrap(), original);
    moved = cell.clone();
    moved.hyperlink = Some(Arc::from("https://example.com"));
    assert_ne!(key(&moved, 0, &[]).unwrap(), original);
    moved = cell.clone();
    moved.width = 1;
    assert_ne!(key(&moved, 0, &[]).unwrap(), original);
    moved = cell.clone();
    moved.text = "😀".into();
    assert_ne!(key(&moved, 0, &[]).unwrap(), original);
    moved.text_size = Some(toyoterm_terminal::TextSize {
        scale: 2,
        numerator: 1,
        denominator: 1,
        vertical_alignment: toyoterm_terminal::TextAlignment::Start,
        horizontal_alignment: toyoterm_terminal::TextAlignment::Start,
        rows: 2,
    });
    assert!(key(&moved, 0, &[]).is_none());
    assert!(
        shared_cell_key(
            &[cell.clone(), cell],
            &style,
            &CellRenderContext {
                row: 0,
                selection: &[],
                colors: &colors
            }
        )
        .is_none()
    );
}

#[test]
fn terminal_rich_text_coalesces_adjacent_cells_with_the_same_attributes() {
    let mut terminal = AlacrittyTerminalBackend::new(10, 2);
    terminal.advance(b"abcdefghij");
    let snapshot = terminal.snapshot();
    let spans = terminal_rich_text(
        &snapshot,
        None,
        "monospace",
        400,
        &test_terminal_colors([220, 225, 232], [9, 11, 14], default_ansi_palette()),
    );

    assert_eq!(
        spans
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<String>(),
        "abcdefghij\n"
    );
    assert_eq!(spans.len(), 2, "one text run plus the row separator");
}

#[test]
fn visual_cursor_uses_the_same_fixed_cell_grid_as_selection() {
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 12,
        rows: 1,
        lines: vec!["wide: 日本語".into()],
        cells: Vec::new(),
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let cursor = CursorState {
        column: 7,
        row: 0,
        visible: true,
        shape: CursorShape::Block,
    };
    let metrics = Metrics::new(14.0, 18.0);
    let mut font_system = configured_font_system(&[]);
    let cell_width = measure_cell_width(&mut font_system, "monospace", 400, 14.0);
    let mut buffer = Buffer::new(&mut font_system, metrics);
    buffer.set_text(
        &snapshot.lines.join("\n"),
        &Attrs::new().family(Family::Monospace),
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(&mut font_system, false);

    assert_eq!(
        pane_cursor_x(cursor, cell_width),
        f32::from(cursor.column) * cell_width
    );
}

#[test]
fn builds_cell_aligned_selection_rectangles() {
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 8,
        rows: 3,
        lines: vec!["alpha".into(), "beta".into(), "gamma".into()],
        cells: Vec::new(),
        selection: vec![
            SelectionSpan {
                row: 0,
                start_column: 2,
                end_column: 4,
            },
            SelectionSpan {
                row: 1,
                start_column: 0,
                end_column: 1,
            },
        ],
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 8.0,
        vertical_padding: 4.0,
    };
    assert_eq!(
        selection_highlight_rects(&snapshot, PaneRect::new(10, 20, 100, 80), layout),
        [PaneRect::new(36, 24, 27, 18), PaneRect::new(18, 42, 18, 18),]
    );
}

#[test]
fn dynamically_reverses_selected_cell_colors() {
    let cell = toyoterm_terminal::TerminalCell {
        column: 0,
        text: "x".into(),
        width: 1,
        text_size: None,
        attributes: CellAttributes {
            foreground: CellColor::Rgb(10, 20, 30),
            background: CellColor::Rgb(40, 50, 60),
            ..CellAttributes::default()
        },
        hyperlink: None,
    };
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 2,
        rows: 1,
        lines: vec!["x ".into()],
        cells: vec![vec![cell.clone()]],
        selection: vec![SelectionSpan {
            row: 0,
            start_column: 0,
            end_column: 1,
        }],
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };
    let mut colors = test_terminal_colors([200, 210, 220], [1, 2, 3], default_ansi_palette());
    colors.selection_background_dynamic = true;
    colors.selection_foreground_dynamic = true;

    assert_eq!(
        selection_reverse_backgrounds(&snapshot, PaneRect::new(0, 0, 100, 40), layout, &colors,),
        [
            (PaneRect::new(0, 0, 9, 18), [10, 20, 30]),
            (PaneRect::new(9, 0, 9, 18), [200, 210, 220]),
        ]
    );

    let mut attributes = cell.attributes;
    apply_selection_foreground(&mut attributes, &snapshot.selection, 0, &cell, &colors);
    assert_eq!(attributes.foreground, CellColor::Rgb(40, 50, 60));
    assert!(!attributes.inverse);
}

#[test]
fn cursor_line_highlight_is_clipped_to_the_pane_content() {
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 8.0,
        vertical_padding: 6.0,
    };
    assert_eq!(
        cursor_line_highlight_rect(PaneRect::new(10, 20, 100, 50), layout, 1),
        Some(PaneRect::new(18, 44, 84, 18))
    );
    assert_eq!(
        cursor_line_highlight_rect(PaneRect::new(10, 20, 100, 50), layout, 9),
        None
    );
}

#[test]
fn cursor_fireworks_surround_the_cursor_and_stay_inside_the_pane() {
    let pane = PaneRect::new(10, 20, 100, 60);
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 8.0,
        vertical_padding: 6.0,
    };
    let sparks = cursor_firework_rects(
        pane,
        layout,
        CursorState {
            column: 3,
            row: 1,
            visible: true,
            shape: CursorShape::Block,
        },
    );

    assert_eq!(sparks.len(), 8);
    assert!(sparks.iter().all(|(rect, _)| {
        rect.x >= pane.x
            && rect.y >= pane.y
            && rect.x.saturating_add(rect.width) <= pane.x.saturating_add(pane.width)
            && rect.y.saturating_add(rect.height) <= pane.y.saturating_add(pane.height)
    }));
    assert!(
        sparks
            .iter()
            .map(|(_, color)| color)
            .collect::<HashSet<_>>()
            .len()
            > 1
    );
}

#[test]
fn builds_status_aware_command_zone_markers_in_the_pane_margin() {
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 8,
        rows: 3,
        lines: Vec::new(),
        cells: Vec::new(),
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: vec![
            toyoterm_terminal::CommandZoneSpan {
                start_row: 0,
                end_row: 1,
                exit_status: Some(0),
            },
            toyoterm_terminal::CommandZoneSpan {
                start_row: 2,
                end_row: 2,
                exit_status: Some(1),
            },
        ],
    };
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 8.0,
        vertical_padding: 4.0,
    };

    assert_eq!(
        command_zone_marker_rects(&snapshot, PaneRect::new(10, 20, 100, 80), layout),
        [
            (PaneRect::new(13, 24, 2, 36), Some(0)),
            (PaneRect::new(13, 60, 2, 18), Some(1)),
        ]
    );
}

#[test]
fn maps_xterm_palette_and_rich_cell_attributes() {
    let ansi = default_ansi_palette();
    assert_eq!(xterm_color(1, &ansi), [205, 0, 0]);
    assert_eq!(xterm_color(21, &ansi), [0, 0, 255]);
    assert_eq!(xterm_color(232, &ansi), [8, 8, 8]);

    let mut colors = test_terminal_colors([200, 200, 200], [0, 0, 0], ansi);
    colors.bold = [10, 20, 30];
    let bold_default = glyph_attrs(
        CellAttributes {
            bold: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &colors,
    );
    assert_eq!(
        bold_default.color_opt,
        Some(GlyphColor::rgba(10, 20, 30, 255))
    );

    colors.link = Some([40, 50, 60]);
    let link = glyph_attrs(CellAttributes::default(), true, "monospace", 400, &colors);
    assert_eq!(link.color_opt, Some(GlyphColor::rgba(40, 50, 60, 255)));

    colors.underline = Some([30, 40, 50]);
    let underline = glyph_attrs(
        CellAttributes {
            underline: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &colors,
    );
    assert_eq!(
        underline.text_decoration.underline_color_opt,
        Some(GlyphColor::rgba(30, 40, 50, 255))
    );

    let mut selected = CellAttributes {
        inverse: true,
        ..CellAttributes::default()
    };
    colors.selection_foreground = Some([70, 80, 90]);
    apply_selection_foreground(
        &mut selected,
        &[SelectionSpan {
            row: 2,
            start_column: 3,
            end_column: 4,
        }],
        2,
        &toyoterm_terminal::TerminalCell {
            column: 3,
            text: "x".into(),
            width: 1,
            text_size: None,
            attributes: CellAttributes::default(),
            hyperlink: None,
        },
        &colors,
    );
    assert_eq!(selected.foreground, CellColor::Rgb(70, 80, 90));
    assert!(!selected.inverse);

    let attrs = glyph_attrs(
        CellAttributes {
            foreground: CellColor::Rgb(1, 2, 3),
            bold: true,
            italic: true,
            dim: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &test_terminal_colors([200, 200, 200], [0, 0, 0], ansi),
    );
    assert_eq!(attrs.color_opt, Some(GlyphColor::rgba(1, 2, 3, 150)));
    assert_eq!(attrs.weight, Weight::BOLD);
    assert_eq!(attrs.style, Style::Italic);

    let inverse = glyph_attrs(
        CellAttributes {
            foreground: CellColor::Indexed(1),
            background: CellColor::Rgb(9, 8, 7),
            inverse: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &test_terminal_colors([200, 200, 200], [0, 0, 0], ansi),
    );
    assert_eq!(inverse.color_opt, Some(GlyphColor::rgba(9, 8, 7, 255)));

    let mut special_colors = test_terminal_colors([200, 200, 200], [0, 0, 0], ansi);
    special_colors.special.bold = Some([11, 22, 33]);
    let special_bold = glyph_attrs(
        CellAttributes {
            bold: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &special_colors,
    );
    assert_eq!(
        special_bold.color_opt,
        Some(GlyphColor::rgba(11, 22, 33, 255))
    );
    special_colors.special.blink = Some([44, 55, 66]);
    let special_blink = glyph_attrs(
        CellAttributes {
            blink: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &special_colors,
    );
    assert_eq!(
        special_blink.color_opt,
        Some(GlyphColor::rgba(44, 55, 66, 255))
    );
    let explicit_bold = glyph_attrs(
        CellAttributes {
            foreground: CellColor::Rgb(1, 2, 3),
            bold: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &special_colors,
    );
    assert_eq!(
        explicit_bold.color_opt,
        Some(GlyphColor::rgba(1, 2, 3, 255))
    );
    special_colors.special.override_ansi = true;
    let overridden_bold = glyph_attrs(
        CellAttributes {
            foreground: CellColor::Rgb(1, 2, 3),
            bold: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &special_colors,
    );
    assert_eq!(
        overridden_bold.color_opt,
        Some(GlyphColor::rgba(11, 22, 33, 255))
    );
    special_colors.special.enabled[0] = false;
    let disabled_bold = glyph_attrs(
        CellAttributes {
            bold: true,
            ..CellAttributes::default()
        },
        false,
        "monospace",
        400,
        &special_colors,
    );
    assert_eq!(
        disabled_bold.color_opt,
        Some(GlyphColor::rgba(200, 200, 200, 255))
    );
}

#[test]
fn locates_only_the_leading_cell_under_the_cursor() {
    let snapshot = TerminalSnapshot {
        columns: 4,
        rows: 1,
        lines: vec!["界x".into()],
        cells: vec![vec![
            toyoterm_terminal::TerminalCell {
                column: 0,
                text: "界".into(),
                width: 2,
                ..toyoterm_terminal::TerminalCell::default()
            },
            toyoterm_terminal::TerminalCell {
                column: 2,
                text: "x".into(),
                width: 1,
                ..toyoterm_terminal::TerminalCell::default()
            },
        ]],
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: Vec::new(),
        images: Vec::new(),
    };
    let cursor = |column| CursorState {
        column,
        row: 0,
        visible: true,
        shape: CursorShape::Block,
    };

    assert_eq!(cursor_cell(&snapshot, cursor(0)).unwrap().text, "界");
    assert!(cursor_cell(&snapshot, cursor(1)).is_none());
    assert_eq!(cursor_cell(&snapshot, cursor(2)).unwrap().text, "x");
}

#[test]
fn block_cursor_text_is_available_without_an_explicit_color() {
    let mut terminal = AlacrittyTerminalBackend::new(8, 2);
    terminal.advance("a界e\u{301}".as_bytes());
    let snapshot = terminal.snapshot();
    for (column, text) in [(0, "a"), (1, "界"), (3, "e\u{301}")] {
        let cursor = CursorState {
            column,
            row: 0,
            visible: true,
            shape: CursorShape::Block,
        };
        assert_eq!(cursor_text_cell(&snapshot, cursor).unwrap().text, text);
        for shape in [CursorShape::Beam, CursorShape::Underline] {
            assert!(cursor_text_cell(&snapshot, CursorState { shape, ..cursor }).is_none());
        }
    }
}

#[test]
fn cursor_text_automatically_contrasts_and_respects_explicit_colors() {
    let mut colors = test_terminal_colors([220; 3], [0; 3], default_ansi_palette());
    for (cursor, expected) in [
        ([255; 3], [0; 3]),
        ([0; 3], [255; 3]),
        ([255, 196, 72], [0; 3]),
        ([0, 0, 255], [255; 3]),
        ([128; 3], [0; 3]),
    ] {
        colors.cursor = cursor;
        assert_eq!(cursor_text_color(&colors), expected);
    }
    colors.cursor_foreground = Some([12, 34, 56]);
    assert_eq!(cursor_text_color(&colors), [12, 34, 56]);
}

#[test]
fn cursor_text_preserves_glyph_layout_and_overrides_cell_colors() {
    let mut font_system = configured_font_system(&[]);
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };
    let style = RenderStyle::default();
    let mut colors = test_terminal_colors([220; 3], [0; 3], default_ansi_palette());
    colors.cursor_foreground = Some([12, 34, 56]);
    colors.special.bold = Some([255, 0, 0]);
    colors.special.enabled[0] = true;
    colors.special.override_ansi = true;
    let mut text = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
    let mut overlay = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
    for (content, width) in [
        ("a", 1),
        ("界", 2),
        ("e\u{301}", 1),
        ("a\u{308}", 1),
        ("😀", 2),
        ("👍🏻", 2),
        ("🇯🇵", 2),
        ("👨‍👩‍👧‍👦", 2),
    ] {
        for size in [
            None,
            Some(toyoterm_terminal::TextSize {
                scale: 2,
                numerator: 1,
                denominator: 2,
                vertical_alignment: toyoterm_terminal::TextAlignment::End,
                horizontal_alignment: toyoterm_terminal::TextAlignment::Center,
                rows: 2,
            }),
        ] {
            let cell = toyoterm_terminal::TerminalCell {
                text: content.into(),
                width,
                text_size: size,
                attributes: CellAttributes {
                    bold: true,
                    italic: true,
                    inverse: true,
                    dim: true,
                    ..CellAttributes::default()
                },
                ..toyoterm_terminal::TerminalCell::default()
            };
            update_terminal_cell_buffer(
                &mut text,
                &mut font_system,
                std::slice::from_ref(&cell),
                layout,
                &style,
                CellRenderContext {
                    row: 0,
                    selection: &[],
                    colors: &colors,
                },
            );
            update_cursor_text_buffer(
                &mut overlay,
                &mut font_system,
                &cell,
                layout,
                &style,
                &colors,
            );
            let original = text.layout_runs().next().unwrap();
            let cursor = overlay.layout_runs().next().unwrap();
            assert_eq!(original.glyphs.len(), cursor.glyphs.len());
            for (original, cursor) in original.glyphs.iter().zip(cursor.glyphs) {
                assert_eq!(
                    (
                        original.font_id,
                        original.glyph_id,
                        original.start,
                        original.end
                    ),
                    (cursor.font_id, cursor.glyph_id, cursor.start, cursor.end)
                );
                assert_eq!(
                    (original.x, original.y, original.w, original.font_size),
                    (cursor.x, cursor.y, cursor.w, cursor.font_size)
                );
                assert_eq!(cursor.color_opt, Some(GlyphColor::rgba(12, 34, 56, 255)));
            }
            let hidden = toyoterm_terminal::TerminalCell {
                attributes: CellAttributes {
                    hidden: true,
                    ..cell.attributes
                },
                ..cell
            };
            update_cursor_text_buffer(
                &mut overlay,
                &mut font_system,
                &hidden,
                layout,
                &style,
                &colors,
            );
            assert!(
                overlay
                    .layout_runs()
                    .flat_map(|run| run.glyphs)
                    .all(|glyph| glyph.color_opt == Some(GlyphColor::rgba(12, 34, 56, 0)))
            );
        }
    }
}

#[test]
fn cursor_glyphs_cover_wide_characters_and_preserve_beam_shape() {
    let mut terminal = AlacrittyTerminalBackend::new(8, 2);
    terminal.advance("界a\u{301}\x1b[1;1H".as_bytes());
    let snapshot = terminal.snapshot();
    let wide = cursor_cell(&snapshot, terminal.cursor()).unwrap();
    assert_eq!(wide.width, 2);
    assert_eq!(
        cursor_glyph(CursorShape::Block, usize::from(wide.width), 1),
        "██"
    );
    assert_eq!(
        cursor_glyph(CursorShape::Underline, usize::from(wide.width), 1),
        "▁▁"
    );
    assert_eq!(
        cursor_glyph(CursorShape::Beam, usize::from(wide.width), 1),
        "▏"
    );

    terminal.advance(b"\x1b[1;3H");
    let snapshot = terminal.snapshot();
    let narrow = cursor_cell(&snapshot, terminal.cursor()).unwrap();
    assert_eq!(narrow.text, "a\u{301}");
    assert_eq!(narrow.width, 1);
    assert_eq!(
        cursor_glyph(CursorShape::Block, usize::from(narrow.width), 1),
        "█"
    );
    assert_eq!(
        cursor_glyph(CursorShape::Underline, usize::from(narrow.width), 1),
        "▁"
    );
    assert_eq!(
        cursor_glyph(CursorShape::Beam, usize::from(narrow.width), 1),
        "▏"
    );
}

#[test]
fn sized_text_cursor_glyphs_preserve_multiple_rows() {
    assert_eq!(cursor_glyph(CursorShape::Block, 4, 2), "████\n████");
    assert_eq!(cursor_glyph(CursorShape::Underline, 4, 2), "\n▁▁▁▁");
    assert_eq!(cursor_glyph(CursorShape::Beam, 4, 2), "▏\n▏");
}

#[test]
fn isolates_and_aligns_kitty_sized_text_runs() {
    let size = toyoterm_terminal::TextSize {
        scale: 2,
        numerator: 1,
        denominator: 2,
        vertical_alignment: toyoterm_terminal::TextAlignment::End,
        horizontal_alignment: toyoterm_terminal::TextAlignment::Center,
        rows: 2,
    };
    let sized = toyoterm_terminal::TerminalCell {
        column: 1,
        text: "ab".into(),
        width: 4,
        text_size: Some(size),
        attributes: CellAttributes {
            background: CellColor::Rgb(10, 20, 30),
            ..CellAttributes::default()
        },
        ..toyoterm_terminal::TerminalCell::default()
    };
    let snapshot = TerminalSnapshot {
        columns: 8,
        rows: 1,
        lines: vec!["xab".into()],
        cells: vec![vec![
            toyoterm_terminal::TerminalCell {
                column: 0,
                text: "x".into(),
                width: 1,
                ..toyoterm_terminal::TerminalCell::default()
            },
            sized.clone(),
        ]],
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: Vec::new(),
        images: Vec::new(),
    };
    let runs = terminal_cell_runs(&snapshot);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].1, [sized]);

    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };
    assert_eq!(sized_text_offsets(&runs[1].1[0], layout), (9.0, 18.0));
    let colors = test_terminal_colors([220; 3], [0; 3], default_ansi_palette());
    assert!(
        terminal_backgrounds(
            &snapshot,
            PaneRect::new(0, 0, 100, 100),
            layout,
            &colors,
            false,
            false,
            1.0,
        )
        .contains(&(PaneRect::new(9, 0, 36, 36), [10, 20, 30]))
    );
    assert_eq!(
        cursor_text_block(
            &snapshot,
            CursorState {
                column: 3,
                row: 1,
                visible: true,
                shape: CursorShape::Block,
            }
        ),
        Some((0, &runs[1].1[0]))
    );
    assert_eq!(
        cursor_text_cell(
            &snapshot,
            CursorState {
                column: 3,
                row: 1,
                visible: true,
                shape: CursorShape::Block,
            }
        ),
        Some(&runs[1].1[0])
    );
}

#[test]
fn builds_background_rectangles_for_indexed_and_inverse_cells() {
    let ansi = default_ansi_palette();
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 4,
        rows: 1,
        lines: vec!["ab".into()],
        cells: vec![vec![
            toyoterm_terminal::TerminalCell {
                column: 0,
                text: "a".into(),
                width: 1,
                text_size: None,
                attributes: CellAttributes {
                    background: CellColor::Indexed(196),
                    ..CellAttributes::default()
                },
                hyperlink: None,
            },
            toyoterm_terminal::TerminalCell {
                column: 1,
                text: "b".into(),
                width: 1,
                text_size: None,
                attributes: CellAttributes {
                    foreground: CellColor::Indexed(21),
                    inverse: true,
                    ..CellAttributes::default()
                },
                hyperlink: None,
            },
        ]],
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let colors = test_terminal_colors([220, 225, 232], [9, 11, 14], ansi);
    let backgrounds = terminal_backgrounds(
        &snapshot,
        PaneRect::new(10, 20, 100, 40),
        TextLayout {
            font_size: 14.0,
            line_height: 18.0,
            cell_width: 9.0,
            horizontal_padding: 4.0,
            vertical_padding: 3.0,
        },
        &colors,
        false,
        false,
        1.0,
    );
    assert_eq!(
        backgrounds,
        [
            (PaneRect::new(14, 23, 9, 18), [255, 0, 0]),
            (PaneRect::new(23, 23, 9, 18), [0, 0, 255]),
        ]
    );
}

#[test]
fn explicit_background_matching_default_still_covers_wallpaper() {
    let mut terminal = AlacrittyTerminalBackend::new(4, 1);
    terminal.advance(b"a\x1b[48;2;9;11;14mb\x1b[0mc");
    let snapshot = terminal.snapshot();
    let colors = test_terminal_colors([220, 225, 232], [9, 11, 14], default_ansi_palette());
    let rectangles = terminal_backgrounds(
        &snapshot,
        PaneRect::new(0, 0, 100, 40),
        TextLayout {
            font_size: 14.0,
            line_height: 18.0,
            cell_width: 9.0,
            horizontal_padding: 0.0,
            vertical_padding: 0.0,
        },
        &colors,
        true,
        false,
        1.0,
    );
    assert_eq!(rectangles.len(), 1);
    assert_eq!(rectangles[0].1, [9, 11, 14]);
}

#[test]
fn maps_matching_cell_backgrounds_to_kitty_opacity() {
    let snapshot = TerminalSnapshot {
        images: Vec::new(),
        columns: 3,
        rows: 1,
        lines: vec!["ab ".into()],
        cells: vec![vec![
            toyoterm_terminal::TerminalCell {
                column: 0,
                text: "a".into(),
                width: 1,
                text_size: None,
                attributes: CellAttributes {
                    background: CellColor::Rgb(255, 0, 0),
                    ..CellAttributes::default()
                },
                hyperlink: None,
            },
            toyoterm_terminal::TerminalCell {
                column: 1,
                text: "b".into(),
                width: 1,
                text_size: None,
                attributes: CellAttributes {
                    background: CellColor::Rgb(0, 255, 0),
                    ..CellAttributes::default()
                },
                hyperlink: None,
            },
        ]],
        selection: Vec::new(),
        search_matches: Vec::new(),
        command_zones: Vec::new(),
    };
    let mut colors = test_terminal_colors([220, 225, 232], [9, 11, 14], default_ansi_palette());
    colors.transparent_backgrounds[0] = Some(TerminalTransparentColor {
        color: [255, 0, 0],
        opacity: Some(0.25),
    });
    colors.transparent_backgrounds[1] = Some(TerminalTransparentColor {
        color: [9, 11, 14],
        opacity: None,
    });
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };

    assert_eq!(
        terminal_transparent_backgrounds(
            &snapshot,
            PaneRect::new(0, 0, 100, 40),
            layout,
            &colors,
            0.6,
        ),
        [
            (PaneRect::new(0, 0, 9, 18), [255, 0, 0], 0.25),
            (PaneRect::new(18, 0, 9, 18), [9, 11, 14], 0.6),
        ]
    );
    assert_eq!(
        terminal_backgrounds(
            &snapshot,
            PaneRect::new(0, 0, 100, 40),
            layout,
            &colors,
            true,
            false,
            0.6,
        ),
        [(PaneRect::new(9, 0, 9, 18), [0, 255, 0])]
    );

    colors.transparent_backgrounds[1] = None;
    assert_eq!(
        terminal_backgrounds(
            &snapshot,
            PaneRect::new(0, 0, 100, 40),
            layout,
            &colors,
            true,
            true,
            0.6,
        ),
        [
            (PaneRect::new(9, 0, 9, 18), [0, 255, 0]),
            (PaneRect::new(18, 0, 9, 18), [9, 11, 14]),
        ]
    );
}

#[test]
fn only_configured_translucent_cells_emit_transparent_rectangles() {
    let mut terminal = AlacrittyTerminalBackend::new(4, 1);
    terminal.advance(b"a\x1b[48;2;255;0;0mb");
    let snapshot = terminal.snapshot();
    let pane = PaneRect::new(0, 0, 36, 18);
    let layout = TextLayout {
        font_size: 14.0,
        line_height: 18.0,
        cell_width: 9.0,
        horizontal_padding: 0.0,
        vertical_padding: 0.0,
    };
    let mut colors = test_terminal_colors([220; 3], [0; 3], default_ansi_palette());
    let red = [255, 0, 0];

    assert!(terminal_transparent_backgrounds(&snapshot, pane, layout, &colors, 0.6).is_empty());
    colors.transparent_backgrounds[0] = Some(TerminalTransparentColor {
        color: red,
        opacity: Some(1.0),
    });
    assert!(terminal_transparent_backgrounds(&snapshot, pane, layout, &colors, 0.6).is_empty());

    colors.transparent_backgrounds[0] = Some(TerminalTransparentColor {
        color: red,
        opacity: None,
    });
    assert!(terminal_transparent_backgrounds(&snapshot, pane, layout, &colors, 1.0).is_empty());
    assert_eq!(
        terminal_transparent_backgrounds(&snapshot, pane, layout, &colors, 0.6),
        [(PaneRect::new(9, 0, 9, 18), red, 0.6)]
    );
}

#[test]
fn parses_configured_render_colors() {
    let style = RenderStyle::from_hex(
        "JetBrains Mono",
        vec!["Noto Sans Mono CJK JP".into(), "Noto Color Emoji".into()],
        500,
        ["#112233", "aabbcc", "#ffffff", "#010203"],
        0.9,
    )
    .unwrap();
    assert_eq!(style.background, [0x11, 0x22, 0x33]);
    assert_eq!(style.font_weight, 500);
    assert_eq!(style.font_fallback.len(), 2);
    assert_eq!(style.foreground, [0xaa, 0xbb, 0xcc]);
    assert_eq!(style.opacity, 0.9);
    let mut custom_ansi = vec!["#000000".to_owned(); 16];
    custom_ansi[1] = "#123456".to_owned();
    let style = RenderStyle::from_hex_with_ansi(
        "mono",
        Vec::new(),
        400,
        ["#000000", "#ffffff", "#ffffff", "#333333"],
        &custom_ansi,
        1.0,
    )
    .unwrap();
    assert_eq!(style.ansi[1], [0x12, 0x34, 0x56]);
    let error = RenderStyle::from_hex(
        "mono",
        Vec::new(),
        400,
        ["bad", "#fff", "#fff", "#fff"],
        1.0,
    )
    .unwrap_err();
    assert_eq!(error.operation(), "parse color");
    assert!(error.message().contains("expected #RRGGBB"));
}

#[test]
fn font_family_resolution_preserves_generic_aliases_and_names() {
    for (name, family) in [
        ("MonoSpace", Family::Monospace),
        ("SANS-SERIF", Family::SansSerif),
        ("Sans Serif", Family::SansSerif),
        ("SeRiF", Family::Serif),
        ("CURSIVE", Family::Cursive),
        ("Fantasy", Family::Fantasy),
        ("Noto Sans 日本語", Family::Name("Noto Sans 日本語")),
        (" sans-serif", Family::Name(" sans-serif")),
    ] {
        assert_eq!(resolve_font_family(name), family);
    }
}

#[test]
fn configured_font_fallback_preserves_user_priority() {
    let fallback = ConfiguredFallback::new(&["CJK First".to_owned(), "Emoji Second".to_owned()]);
    assert_eq!(
        &fallback.common_fallback()[..2],
        &["CJK First", "Emoji Second"]
    );
    for script in [Script::Han, Script::Hiragana, Script::Katakana] {
        let families = fallback.script_fallback(script, "ja-JP");
        assert_eq!(&families[..2], &["CJK First", "Emoji Second"]);
        assert_eq!(
            &families[2..],
            PlatformFallback.script_fallback(script, "ja")
        );
    }
    // A cached Japanese result must not bleed into another explicit locale.
    let families = fallback.script_fallback(Script::Han, "ko-KR");
    assert_eq!(&families[..2], &["CJK First", "Emoji Second"]);
    assert_eq!(
        &families[2..],
        PlatformFallback.script_fallback(Script::Han, "ko")
    );
    let families = fallback.script_fallback(Script::Han, "zh-Hant-TW");
    assert_eq!(
        &families[2..],
        PlatformFallback.script_fallback(Script::Han, "zh-TW")
    );
    assert_eq!(
        fallback.script_fallback(Script::Unknown, "ja-JP"),
        &["CJK First", "Emoji Second"]
    );
}

fn memory_test_face(family: &str, source: glyphon::fontdb::Source) -> glyphon::fontdb::FaceInfo {
    glyphon::fontdb::FaceInfo {
        id: glyphon::fontdb::ID::dummy(),
        source,
        index: 0,
        families: vec![(
            family.to_owned(),
            glyphon::fontdb::Language::English_UnitedStates,
        )],
        post_script_name: family.to_owned(),
        style: Style::Normal,
        weight: Weight::NORMAL,
        stretch: glyphon::fontdb::Stretch::Normal,
        monospaced: true,
    }
}

#[test]
fn generic_monospace_resolves_available_family_without_loading_font_data() {
    let mut database = glyphon::fontdb::Database::new();
    let source = glyphon::fontdb::Source::Binary(Arc::new(Vec::<u8>::new()));
    database.push_face_info(memory_test_face("Installed Mono", source.clone()));
    database.set_monospace_family("Missing Platform Default");
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 400),
        "Installed Mono"
    );
    assert_eq!(
        resolved_font_family_name(&database, "Custom Family", 400),
        "Custom Family"
    );
    database.push_face_info(memory_test_face("Preferred Mono", source));
    database.set_monospace_family("Preferred Mono");
    assert_eq!(
        resolved_font_family_name(&database, "MONOSPACE", 400),
        "Preferred Mono"
    );
    assert_eq!(font_memory_stats(&database).mapped_source_bytes, 0);
}

#[test]
fn generic_monospace_preserves_unavailable_static_weights() {
    let mut database = glyphon::fontdb::Database::new();
    let source = glyphon::fontdb::Source::Binary(Arc::new(Vec::<u8>::new()));
    database.push_face_info(memory_test_face("Platform Mono", source.clone()));
    database.set_monospace_family("Platform Mono");
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 600),
        "monospace"
    );
    let mut semibold = memory_test_face("Semibold Mono", source);
    semibold.weight = Weight(600);
    database.push_face_info(semibold);
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 600),
        "Semibold Mono"
    );
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 1),
        "monospace"
    );
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 1000),
        "monospace"
    );
}

#[test]
fn generic_monospace_verifies_variable_weight_range_before_using_named_path() {
    // A minimal SFNT with one fvar axis is sufficient for metadata inspection.
    // No installed font or copyrighted font fixture is needed for this case.
    let mut data = Vec::new();
    data.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 16, 0, 0, 0, 0]);
    data.extend_from_slice(b"fvar");
    data.extend_from_slice(&0_u32.to_be_bytes());
    data.extend_from_slice(&28_u32.to_be_bytes());
    data.extend_from_slice(&36_u32.to_be_bytes());
    for value in [1_u16, 0, 16, 2, 1, 20, 0, 4] {
        data.extend_from_slice(&value.to_be_bytes());
    }
    data.extend_from_slice(b"wght");
    for value in [100_i32, 400, 900] {
        data.extend_from_slice(&(value * 65_536).to_be_bytes());
    }
    data.extend_from_slice(&0_u16.to_be_bytes());
    data.extend_from_slice(&256_u16.to_be_bytes());
    let mut database = glyphon::fontdb::Database::new();
    database.push_face_info(memory_test_face(
        "Variable Mono",
        glyphon::fontdb::Source::Binary(Arc::new(data)),
    ));
    database.set_monospace_family("Variable Mono");
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 600),
        "Variable Mono"
    );
    assert_eq!(
        resolved_font_family_name(&database, "monospace", 1000),
        "monospace"
    );
}

#[test]
fn font_memory_counts_shared_collection_data_once() {
    let mut database = glyphon::fontdb::Database::new();
    let data = Arc::new(vec![0_u8; 128]);
    let source = glyphon::fontdb::Source::SharedFile("collection.ttc".into(), data);
    database.push_face_info(memory_test_face("Face One", source.clone()));
    database.push_face_info(memory_test_face("Face Two", source));
    database.push_face_info(memory_test_face(
        "Separate Mapping",
        glyphon::fontdb::Source::SharedFile("collection.ttc".into(), Arc::new(vec![0_u8; 64])),
    ));
    assert_eq!(
        font_memory_stats(&database),
        FontMemoryStats {
            faces: 3,
            mapped_faces: 3,
            mapped_files: 1,
            mapped_source_bytes: 192
        }
    );
}

#[test]
fn generic_monospace_shaping_does_not_map_unused_monospaced_family() {
    use glyphon::cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider};

    let installed = configured_font_system(&[]);
    let database = installed.db();
    // The shaper lays out both the width probe and its ellipsis. The primary
    // must support both for this test to rule out legitimate fallback.
    let Some(primary) = database.faces().find(|face| {
        face.monospaced
            && !face.post_script_name.contains("Emoji")
            && matches!(face.source, glyphon::fontdb::Source::File(_))
            && database
                .with_face_data(face.id, |data, index| {
                    FontRef::from_index(data, index).is_ok_and(|font| {
                        let charmap = font.charmap();
                        ['0', '…'].into_iter().all(|character| {
                            charmap
                                .map(character)
                                .is_some_and(|glyph| glyph != GlyphId::NOTDEF)
                        })
                    })
                })
                .unwrap_or(false)
    }) else {
        return;
    };
    let Some(unused) = installed.db().faces().find(|face| {
        face.monospaced
            && matches!((&primary.source, &face.source),
            (glyphon::fontdb::Source::File(primary_path), glyphon::fontdb::Source::File(path))
                if primary_path != path)
    }) else {
        return;
    };
    let mut primary = primary.clone();
    primary.families = vec![(
        "Memory Test Primary".to_owned(),
        glyphon::fontdb::Language::English_UnitedStates,
    )];
    primary.style = Style::Normal;
    primary.weight = Weight::NORMAL;
    let mut unused = unused.clone();
    unused.families = vec![(
        "Memory Test Unused".to_owned(),
        glyphon::fontdb::Language::English_UnitedStates,
    )];
    unused.style = Style::Normal;
    unused.weight = Weight::NORMAL;
    let mut database = glyphon::fontdb::Database::new();
    database.push_face_info(primary);
    let unused_id = database.push_face_info(unused);
    database.set_monospace_family("Memory Test Primary");
    database.set_sans_serif_family("Memory Test Unused");
    let mut fonts = FontSystem::new_with_locale_and_db("en-US".to_owned(), database);
    let width = measure_cell_width(&mut fonts, "monospace", 400, 14.0);
    assert_eq!(
        width,
        measure_cell_width(&mut fonts, "Memory Test Primary", 400, 14.0)
    );
    assert!(matches!(
        fonts.db().face(unused_id).unwrap().source,
        glyphon::fontdb::Source::File(_)
    ));
    assert_eq!(font_memory_stats(fonts.db()).mapped_files, 1);
}

#[test]
fn device_loss_is_reported_once_for_renderer_recovery() {
    let state = DeviceLossState::default();
    let callback_state = state.clone();
    assert!(!state.take_lost());

    callback_state.mark_lost();
    assert!(state.take_lost());
    assert!(!state.take_lost());
}

#[test]
fn classifies_recoverable_surface_failures() {
    assert_eq!(
        surface_recovery_action(&CurrentSurfaceTexture::Timeout),
        Some(SurfaceRecoveryAction::Skip)
    );
    assert_eq!(
        surface_recovery_action(&CurrentSurfaceTexture::Occluded),
        Some(SurfaceRecoveryAction::Skip)
    );
    assert_eq!(
        surface_recovery_action(&CurrentSurfaceTexture::Outdated),
        Some(SurfaceRecoveryAction::Reconfigure)
    );
    assert_eq!(
        surface_recovery_action(&CurrentSurfaceTexture::Lost),
        Some(SurfaceRecoveryAction::Recreate)
    );
    assert_eq!(
        surface_recovery_action(&CurrentSurfaceTexture::Validation),
        Some(SurfaceRecoveryAction::Fail)
    );
}

#[test]
fn unavailable_surface_never_starts_frame_preparation() {
    for action in [
        SurfaceRecoveryAction::Skip,
        SurfaceRecoveryAction::Reconfigure,
        SurfaceRecoveryAction::Recreate,
        SurfaceRecoveryAction::Fail,
    ] {
        let mut prepared = false;
        let result = after_surface_acquisition(FrameStart::<()>::Unavailable(action), |_| {
            prepared = true;
        });

        assert_eq!(result, Err(action));
        assert!(!prepared, "GPU preparation ran for {action:?}");
    }
}

#[test]
fn successful_frame_lifecycle_acquires_before_prepare_submit_and_present() {
    let mut lifecycle = vec!["acquire"];
    let outcome = after_surface_acquisition(
        FrameStart::Acquired(AcquiredFrame {
            texture: (),
            suboptimal: false,
        }),
        |frame| {
            assert!(!frame.suboptimal);
            lifecycle.extend(["prepare", "encode", "submit", "present"]);
            RenderOutcome::Presented
        },
    );

    assert_eq!(outcome, Ok(RenderOutcome::Presented));
    assert_eq!(
        lifecycle,
        ["acquire", "prepare", "encode", "submit", "present"]
    );
}

#[test]
fn selects_a_supported_transparency_mode() {
    let supported = [
        CompositeAlphaMode::Opaque,
        CompositeAlphaMode::PreMultiplied,
    ];
    assert_eq!(
        preferred_alpha_mode(&supported, 0.8),
        CompositeAlphaMode::PreMultiplied
    );
    assert_eq!(
        preferred_alpha_mode(&supported, 1.0),
        if cfg!(target_os = "windows") {
            CompositeAlphaMode::PreMultiplied
        } else {
            CompositeAlphaMode::Opaque
        }
    );
    assert_eq!(
        preferred_alpha_mode(&[CompositeAlphaMode::Opaque], 0.8),
        CompositeAlphaMode::Auto
    );
    assert_eq!(
        preferred_alpha_mode_for_content(&supported, 1.0, true),
        CompositeAlphaMode::PreMultiplied
    );
    assert_eq!(
        transparent_cell_fill([255, 0, 0], 0.5, CompositeAlphaMode::PreMultiplied, false,),
        [0.5, 0.0, 0.0, 0.5]
    );
    assert_eq!(
        transparent_cell_fill([255, 0, 0], 0.5, CompositeAlphaMode::PreMultiplied, true,),
        [1.0, 0.0, 0.0, 0.5]
    );
}

#[test]
fn opacity_transitions_update_alpha_mode_and_clear_color() {
    let supported = [
        CompositeAlphaMode::Opaque,
        CompositeAlphaMode::PostMultiplied,
    ];
    let mut style = RenderStyle::default();
    for opacity in [1.0, 0.8, 0.0, 0.5, 1.0] {
        style.opacity = opacity;
        let mode = preferred_alpha_mode(&supported, opacity);
        assert_eq!(
            mode,
            if cfg!(target_os = "windows") || opacity < 1.0 {
                CompositeAlphaMode::PostMultiplied
            } else {
                CompositeAlphaMode::Opaque
            }
        );
        let clear = clear_color(&style, mode);
        assert_eq!(clear.a, f64::from(opacity));
        assert_eq!(
            clear.r,
            f64::from(srgb_channel_to_linear(style.background[0]))
        );
    }
}

#[test]
#[cfg(target_os = "windows")]
fn windows_opacity_rounding_keeps_the_same_compositor_mode() {
    // Ruby arithmetic uses f64, then native configuration narrows to f32.
    let rounded_one = (0.9_f64 + 0.1) as f32;
    let just_below_one = f32::from_bits(1.0_f32.to_bits() - 1);
    for supported in [
        vec![
            CompositeAlphaMode::Opaque,
            CompositeAlphaMode::PreMultiplied,
        ],
        vec![
            CompositeAlphaMode::Opaque,
            CompositeAlphaMode::PostMultiplied,
        ],
        vec![CompositeAlphaMode::Opaque, CompositeAlphaMode::Inherit],
        vec![CompositeAlphaMode::Opaque],
    ] {
        let initial_mode = preferred_alpha_mode(&supported, 0.9);
        for opacity in [0.9, rounded_one, 0.9, just_below_one, 1.0, 0.8, 0.0, 1.0] {
            let mode = preferred_alpha_mode(&supported, opacity);
            assert_eq!(mode, initial_mode);
            let style = RenderStyle {
                opacity,
                ..RenderStyle::default()
            };
            let clear = clear_color(&style, mode);
            assert_eq!(clear.a, f64::from(opacity));
            let background = f64::from(srgb_channel_to_linear(style.background[0]));
            assert_eq!(
                clear.r,
                if mode == CompositeAlphaMode::PreMultiplied {
                    background * f64::from(opacity)
                } else {
                    background
                }
            );
        }
    }
}

#[test]
fn converts_configured_srgb_colors_to_linear_gpu_values() {
    let converted = rgba([0x1a, 0x1b, 0x26], 1.0);
    assert!((converted[0] - 0.0103298).abs() < 0.000001);
    assert!((converted[1] - 0.0109601).abs() < 0.000001);
    assert!((converted[2] - 0.0193824).abs() < 0.000001);
    assert_eq!(converted[3], 1.0);

    assert_eq!(rgba([0, 0, 0], 0.5), [0.0, 0.0, 0.0, 0.5]);
    assert_eq!(rgba([255, 255, 255], 1.0), [1.0, 1.0, 1.0, 1.0]);
}

#[test]
fn terminal_tab_color_overrides_configured_active_and_inactive_colors() {
    let style = RenderStyle::default();
    assert_eq!(
        tab_fill_color(&style, Some([255, 0, 0]), true),
        [1.0, 0.0, 0.0, 1.0]
    );
    assert_eq!(
        tab_fill_color(&style, Some([0, 255, 0]), false),
        [0.0, 1.0, 0.0, 0.96]
    );
    assert_eq!(
        tab_fill_color(&style, None, true),
        rgba(style.tab_active, 1.0)
    );
}

#[test]
fn tab_indicator_is_inset_and_centered() {
    assert_eq!(
        tab_indicator_rect(PaneRect::new(10, 20, 160, 30)),
        PaneRect::new(17, 32, 6, 6)
    );
    assert_eq!(
        tab_indicator_rect(PaneRect::new(10, 20, 8, 4)),
        PaneRect::new(17, 20, 1, 4)
    );
}

#[test]
fn terminal_background_override_replaces_the_pane_base_color() {
    let style = RenderStyle::default();
    let mut colors = test_terminal_colors(style.foreground, style.background, style.ansi);
    assert_eq!(pane_background_override(&style, colors), None);
    colors.background = [1, 2, 3];
    assert_eq!(pane_background_override(&style, colors), Some([1, 2, 3]));
}
