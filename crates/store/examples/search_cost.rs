//! What a search costs on a real store: how long, and how much memory.
//!
//!     cargo run -p peakmail-store --example search_cost -- <mail.db> <query>…
//!
//! Prints counts, times and bytes, never what was found.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use peakmail_store::{Query, Scope, Store};

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        PEAK.fetch_max(NOW.fetch_add(layout.size(), Relaxed) + layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("the store's path");
    let store = Store::open(path)?;
    let reader = store.list_reader()?.expect("a store on disk");

    println!("{:<28} {:>8} {:>9} {:>9} {:>10} {:>10} {:>10}", "query", "rows", "first ms", "again ms", "kept KB", "peak KB", "sqlite KB");
    for text in args {
        let query = Query::Text(text.clone());
        let run = || -> anyhow::Result<_> {
            let before = NOW.load(Relaxed);
            PEAK.store(before, Relaxed);
            // SQLite allocates for itself, which the counter above never sees.
            // SAFETY: both only read, or reset, a counter SQLite keeps.
            let held = unsafe {
                rusqlite::ffi::sqlite3_memory_highwater(1);
                rusqlite::ffi::sqlite3_memory_used()
            };
            let started = Instant::now();
            let rows = reader.conversations(Scope::Everything, &query, 200_000)?;
            let took = started.elapsed().as_secs_f64() * 1000.0;
            let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) } - held;
            Ok((rows.len(), took, NOW.load(Relaxed) - before, PEAK.load(Relaxed) - before, sqlite))
        };
        let (_, first, ..) = run()?;
        let (rows, again, kept, peak, sqlite) = run()?;
        println!("{text:<28} {rows:>8} {first:>9.0} {again:>9.0} {:>10} {:>10} {:>10}", kept / 1024, peak / 1024, sqlite / 1024);
    }
    Ok(())
}
