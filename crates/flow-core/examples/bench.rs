//! Release-mode ingest + snapshot timings. Run with:
//! `cargo run -p flow-core --example bench --release`

use std::time::Instant;

use flow_core::{sample, AnalyticsEngine, EngineConfig};
use serde_json;

fn main() {
    let mut engine = AnalyticsEngine::new(EngineConfig::default());
    let tape = sample::generate_sample();

    let t0 = Instant::now();
    engine.on_events(&tape.events);
    let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let snap20 = engine.snapshot("NQ", 20).expect("NQ snapshot");
    let snap20_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let snap_full = engine.snapshot("NQ", 45_000).expect("NQ full snapshot");
    let snap_full_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    let _json = serde_json::to_string(&snap20).expect("json");
    let json20_ms = t3.elapsed().as_secs_f64() * 1000.0;

    let t4 = Instant::now();
    let _json_full = serde_json::to_string(&snap_full).expect("json full");
    let json_full_ms = t4.elapsed().as_secs_f64() * 1000.0;

    println!("events={}", tape.events.len());
    println!("candles_full={}", snap_full.candles.len());
    println!("ingest_ms={ingest_ms:.2}");
    println!("snapshot_20_ms={snap20_ms:.2}");
    println!("snapshot_45000_ms={snap_full_ms:.2}");
    println!("json_20_ms={json20_ms:.2}");
    println!("json_45000_ms={json_full_ms:.2}");
}