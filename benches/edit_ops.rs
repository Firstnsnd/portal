//! ICH/DCH (insert/delete character) benchmarks.
//! These are batch cell shifts: TUI redraws (vim, tmux) emit them constantly
//! while scrolling/redrawing lines, so per-character Vec::insert/remove churn
//! shows up as interactive latency.

use criterion::{criterion_group, criterion_main, Criterion};
use portal::terminal::TerminalGrid;

fn filled_grid(cols: usize, rows: usize) -> TerminalGrid {
    let mut grid = TerminalGrid::new(cols, rows);
    for r in 0..grid.rows {
        for c in 0..grid.cols {
            grid.cells[r][c].c = char::from_u32(0x41 + (c % 26) as u32).unwrap_or('a');
        }
    }
    grid.cursor_row = 25;
    grid.cursor_col = 0;
    grid
}

fn bench_edit_ops(c: &mut Criterion) {
    let mut group = c.benchmark_group("grid_edit_ops");
    group.bench_function("ich_full_row_200_cols", |b| {
        b.iter_batched(
            || filled_grid(200, 50),
            |mut g| {
                criterion::black_box(g.insert_chars(200));
            },
            criterion::BatchSize::SmallInput,
        );
    });
    group.bench_function("dch_full_row_200_cols", |b| {
        b.iter_batched(
            || filled_grid(200, 50),
            |mut g| {
                criterion::black_box(g.delete_chars(200));
            },
            criterion::BatchSize::SmallInput,
        );
    });
    group.finish();
}

criterion_group!(benches, bench_edit_ops);
criterion_main!(benches);
