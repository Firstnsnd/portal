//! 全历史搜索基准：30k 行伪文本滚动缓冲上的 warm（增量索引剪枝）与 cold
//! （失效重建）两条路径。索引仅是过滤器，匹配始终从活 cell 现建文本。

use criterion::{criterion_group, criterion_main, Criterion};
use portal::terminal::TerminalGrid;

/// Deterministic pseudo-text corpus — same generator as the probe in
/// `crates/portal-core/src/terminal/tests.rs`, duplicated here because benches are a separate
/// crate.
fn corpus_line(i: usize, width: usize) -> String {
    const WORDS: [&str; 12] = [
        "error",
        "connection",
        "refused",
        "terminal",
        "scrollback",
        "handler",
        "fleet",
        "world",
        "你好世界",
        "Portal",
        "SSH",
        "session",
    ];
    let mut line = String::new();
    let mut h = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    while line.chars().count() + 14 < width {
        h = h.rotate_left(17).wrapping_add(0x2545_F491_4F6C_DD1D);
        line.push_str(WORDS[(h % WORDS.len() as u64) as usize]);
        line.push(' ');
    }
    if i % 97 == 0 {
        line.push_str(" needlemarker");
    }
    line
}

fn text_grid() -> TerminalGrid {
    let mut grid = TerminalGrid::with_scrollback_limit(200, 50, 100 * 1024 * 1024);
    for i in 0..30_000 {
        let line = corpus_line(i, 180);
        // Write the top row's cells directly (attrs don't affect search) and
        // scroll it into scrollback through the real path.
        grid.cursor_row = 0;
        grid.cursor_col = 0;
        for (col, c) in line.chars().enumerate() {
            grid.cells[0][col].c = c;
        }
        grid.cursor_col = line.chars().count();
        grid.scroll_up(0, grid.scroll_bottom);
    }
    grid
}

fn bench_search(c: &mut Criterion) {
    let mut group = c.benchmark_group("grid_search");

    // Warm: index in sync, scrollback rows pruned by bigram candidates.
    let mut grid = text_grid();
    let warm = grid.search("connection", false);
    assert!(!warm.is_empty());
    group.bench_function("search_warm_index_30000_rows", |b| {
        b.iter(|| {
            criterion::black_box(grid.search("connection", false));
        });
    });

    // Cold: index invalidated per iteration — rebuild + search, i.e. the
    // worst case (roughly the old full-scan cost plus index bookkeeping).
    group.bench_function("search_cold_rebuild_30000_rows", |b| {
        b.iter(|| {
            grid.invalidate_search_index();
            criterion::black_box(grid.search("connection", false));
        });
    });

    group.finish();
}

criterion_group!(benches, bench_search);
criterion_main!(benches);
