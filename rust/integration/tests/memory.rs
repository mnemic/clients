// SPDX-License-Identifier: Apache-2.0

//! A large streamed query read slowly through both APIs: the heap the client holds stays bounded by its row buffer,
//! far below the result's size, because the connection stops reading the socket while the buffer is full. The test
//! binary counts every allocation, so it holds this one test alone.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mnemic::Statement;
use mnemic_integration::{Database, servers};

/// The system allocator, counting the bytes allocated now and the most since the last reset.
struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
// SAFETY: every call goes to the system allocator with the caller's own arguments; the counters only observe.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout is passed on unchanged.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the pointer came from `alloc` with this layout.
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const ROWS: usize = 50_000;
const TEXT: usize = 2_000;
const BUFFER: usize = 1 << 20;

/// Starts a measurement: the peak becomes the bytes allocated now, which it returns.
fn reset_peak() -> usize {
    let now = CURRENT.load(Ordering::Relaxed);
    PEAK.store(now, Ordering::Relaxed);
    now
}

fn check(name: &str, start: usize, count: usize) {
    let grown = PEAK.load(Ordering::Relaxed).saturating_sub(start);
    let total = ROWS * TEXT;
    println!("{name}: {count} rows, {total} bytes of text, the heap grew at most {grown} bytes");
    assert_eq!(count, ROWS, "{name}: every row arrived");
    assert!(grown < 8 << 20, "{name}: the heap grew {grown} bytes while streaming {total}");
}

#[test]
fn a_large_streamed_query_holds_bounded_memory() {
    let servers = servers();
    let database = Database::create(&servers, "rust_large");
    let config = database.config().with_row_buffer_bytes(BUFFER);
    let conn = mnemic::blocking::Connection::connect_with(&config).unwrap();
    conn.execute("BEGIN MIGRATION 0").unwrap();
    conn.execute("CREATE COLLECTION [Big].[Rows] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Text] STRING NOT NULL)")
        .unwrap();
    conn.execute("COMMIT MIGRATION").unwrap();
    let text = "x".repeat(TEXT);
    for batch in 0..ROWS / 1000 {
        let documents: Vec<String> =
            (0..1000).map(|i| format!("([Id]: {}, [Text]: @text)", batch * 1000 + i)).collect();
        let insert = format!("INSERT INTO [Big].[Rows] ({})", documents.join(", "));
        conn.execute(Statement::new(insert).bind("text", text.as_str())).unwrap();
    }
    let query = "FROM [Big].[Rows] ORDER BY [Id] SELECT [Id], [Text]";

    let start = reset_peak();
    let mut count = 0;
    for row in conn.query(query).unwrap() {
        row.unwrap();
        count += 1;
        if count % 10_000 == 0 {
            // A slow reader: the server waits rather than the client's heap filling.
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    check("blocking", start, count);
    conn.close().unwrap();

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let conn = mnemic::Connection::connect_with(&config).await.unwrap();
        let start = reset_peak();
        let mut rows = conn.query(query).await.unwrap();
        let mut count = 0;
        while let Some(row) = rows.next().await {
            row.unwrap();
            count += 1;
            if count % 10_000 == 0 {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        check("async", start, count);
        conn.close().await.unwrap();
    });
}
