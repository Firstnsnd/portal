//! 绘制命令构建基准。
//! 度量 core 侧 `build_draw_commands` 每帧成本(run 分段 + 选区/搜索/光标覆盖),
//! 以及 caller 复用 scratch buffer 与每帧新分配 Vec 的差值。

use criterion::{criterion_group, criterion_main, Criterion};
use portal::model::session::SearchMatch;
use portal::terminal::draw::{
    build_draw_commands, cursor_is_active, pixel_to_cell, DrawCmd, DrawCursorState, DrawMetrics,
    DrawPalette, DrawScene, DrawUrlSpan, DrawViewport,
};
use portal::terminal::TerminalCell;

const COLS: usize = 200;
const ROWS: usize = 50;
const SCROLLBACK: usize = 2_000;

fn metrics() -> DrawMetrics {
    DrawMetrics {
        origin_x: 0.0,
        origin_y: 0.0,
        char_width: 8.0,
        line_height: 16.0,
    }
}

fn viewport(offset: usize) -> DrawViewport {
    DrawViewport {
        scrollback_len: SCROLLBACK,
        offset,
        grid_cols: COLS,
        grid_rows: ROWS,
        view_rows: ROWS,
    }
}

fn palette() -> DrawPalette {
    DrawPalette {
        selection: (80, 140, 255, 60),
        search_match: (255, 200, 0, 80),
        search_match_current: (255, 160, 0, 120),
        cursor: (220, 220, 220, 255),
        cursor_unfocused: (220, 220, 220, 140),
        url_underline: (80, 140, 255, 255),
    }
}

/// 全默认单元格行(绝大多数滚动回缓冲的样子)。
fn plain_row() -> Vec<TerminalCell> {
    vec![TerminalCell::default(); COLS]
}

/// 混合属性行:每 10 列换一种样式,含彩色背景、bold/dim/underline/inverse、
/// 每 40 列一个 CJK 宽字符(solo run),走全部分支。
fn styled_row(r: usize) -> Vec<TerminalCell> {
    let mut row = Vec::with_capacity(COLS);
    let mut col = 0;
    while col < COLS {
        if col.is_multiple_of(40) && col + 1 < COLS {
            let c = TerminalCell {
                c: '漢',
                bold: r.is_multiple_of(3),
                ..TerminalCell::default()
            };
            row.push(c);
            let cont = TerminalCell {
                c: ' ',
                wide_continuation: true,
                ..TerminalCell::default()
            };
            row.push(cont);
            col += 2;
            continue;
        }
        let style = (col / 10 + r) % 6;
        // Attribute fields are set per style below; clippy's
        // field_reassign_with_default only fires on the first assignment
        // after ::default(), which the initializer handles.
        #[allow(clippy::field_reassign_with_default)]
        let mut c = TerminalCell {
            c: (b'a' + (col % 26) as u8) as char,
            ..TerminalCell::default()
        };
        match style {
            0 => c.bg_color = (30, 30, 60),
            1 => c.bold = true,
            2 => c.dim = true,
            3 => c.underline = true,
            4 => c.inverse = true,
            _ => c.strikethrough = true,
        }
        row.push(c);
        col += 1;
    }
    row
}

fn build_with_reuse<'a>(
    rows: &'a [Vec<TerminalCell>],
    scene_extra: impl FnOnce(&mut DrawScene<'a>),
) {
    let mut cmds: Vec<DrawCmd> = Vec::with_capacity(1024);
    let mut scene = DrawScene {
        rows,
        cursor: DrawCursorState {
            col: 3,
            row: 4,
            visible: true,
            focused: true,
            blink_on: true,
        },
        selection: None,
        search: None,
        search_current: None,
        hovered_url: None,
        metrics: metrics(),
        viewport: viewport(0),
        palette: palette(),
    };
    scene_extra(&mut scene);
    // 复用路径:clear 保容量,和 render.rs 的 scratch 语义一致。
    for _ in 0..100 {
        cmds.clear();
        build_draw_commands(&scene, &mut cmds);
        criterion::black_box(&cmds);
    }
}

fn bench_draw_cmds(c: &mut Criterion) {
    let plain: Vec<Vec<TerminalCell>> = (0..ROWS).map(|_| plain_row()).collect();
    let styled: Vec<Vec<TerminalCell>> = (0..ROWS).map(styled_row).collect();

    let mut group = c.benchmark_group("draw_cmds");

    group.bench_function("plain_200x50", |b| {
        b.iter(|| build_with_reuse(&plain, |_| {}));
    });

    group.bench_function("styled_200x50", |b| {
        b.iter(|| build_with_reuse(&styled, |_| {}));
    });

    // 满覆盖场景:上滚 10 行 + 跨 10 行选区 + 20 个搜索匹配(第 7 个为 current)
    // + URL span + 非聚焦光标。
    group.bench_function("styled_offset10_sel_search", |b| {
        let matches: Vec<SearchMatch> = (0..20)
            .map(|i| SearchMatch {
                row: i * 3 % ROWS,
                col_start: i * 7 % (COLS - 5),
                col_end: i * 7 % (COLS - 5) + 5,
            })
            .collect();
        b.iter(|| {
            build_with_reuse(&styled, |s| {
                s.viewport.offset = 10;
                s.selection = Some(((2, 5), (11, 40)));
                s.search = Some(&matches);
                s.search_current = Some(7);
                s.hovered_url = Some(DrawUrlSpan {
                    screen_row: 6,
                    start_col: 20,
                    end_col: 45,
                });
                s.cursor.focused = false;
            })
        });
    });

    // 每帧新分配对照:同 styled 场景,但 Vec 每帧重建,暴露分配成本差。
    group.bench_function("styled_fresh_alloc", |b| {
        let scene = DrawScene {
            rows: &styled,
            cursor: DrawCursorState {
                col: 3,
                row: 4,
                visible: true,
                focused: true,
                blink_on: true,
            },
            selection: None,
            search: None,
            search_current: None,
            hovered_url: None,
            metrics: metrics(),
            viewport: viewport(0),
            palette: palette(),
        };
        b.iter(|| {
            let mut cmds = Vec::new();
            build_draw_commands(&scene, &mut cmds);
            criterion::black_box(cmds);
        });
    });

    // 输入路径热点:pixel_to_cell(拖选/点击的每移动事件调用)。
    group.bench_function("pixel_to_cell_hot", |b| {
        let m = metrics();
        let vp = viewport(0);
        b.iter(|| {
            let mut acc = (0usize, 0usize);
            for i in 0..1000 {
                let px = (i % 400) as f32 * 1.7;
                let py = (i % 90) as f32 * 3.1;
                let cell = pixel_to_cell(px, py, m, vp);
                acc.0 ^= cell.0;
                acc.1 ^= cell.1;
            }
            criterion::black_box(acc)
        });
    });

    // 光标门:builder 每帧先过 cursor_is_active,确认可忽略。
    group.bench_function("cursor_is_active", |b| {
        let cur = DrawCursorState {
            col: 100,
            row: 25,
            visible: true,
            focused: true,
            blink_on: true,
        };
        let vp = viewport(0);
        b.iter(|| {
            let mut on = false;
            for _ in 0..1000 {
                on ^= cursor_is_active(&cur, &vp);
            }
            criterion::black_box(on)
        });
    });

    group.finish();
}

criterion_group!(benches, bench_draw_cmds);
criterion_main!(benches);
