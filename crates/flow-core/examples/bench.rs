//! Release-mode ingest + snapshot timings. Run with:
//! `cargo run -p flow-core --example bench --release`

use std::time::Instant;

use flow_core::{sample, AnalyticsEngine, EngineConfig};
use serde_json;

const ITERS: usize = 7;

fn median_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    samples[ITERS / 2]
}

fn bench<F: FnMut()>(mut f: F) -> f64 {
    let mut samples = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let t0 = Instant::now();
        f();
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    median_ms(&mut samples)
}

fn main() {
    let tape = sample::generate_sample();

    let ingest_ms = {
        let events = &tape.events;
        bench(|| {
            let mut e = AnalyticsEngine::new(EngineConfig::default());
            e.on_events(events);
        })
    };

    let mut engine = AnalyticsEngine::new(EngineConfig::default());
    engine.on_events(&tape.events);

    let snapshot_20_ms = bench(|| {
        let _ = engine.snapshot("NQ", 20);
    });
    let snapshot_full_ms = bench(|| {
        let _ = engine.snapshot("NQ", 45_000);
    });

    let snap20 = engine.snapshot("NQ", 20).expect("snapshot");
    let snap_full = engine.snapshot("NQ", 45_000).expect("full");

    let json_20_ms = bench(|| {
        let _ = serde_json::to_string(&snap20).unwrap();
    });
    let json_full_ms = bench(|| {
        let _ = serde_json::to_string(&snap_full).unwrap();
    });

    // Alternate roots so a single-entry whole-profile cache cannot hide work.
    let snapshot_after_time_advance_ms = bench(|| {
        let _ = engine.snapshot("ES", 45_000);
        let _ = engine.snapshot("NQ", 45_000);
    });

    let clone_ms = bench(|| {
        let _ = engine.clone();
    });

    println!("events={}", tape.events.len());
    println!("candles_full={}", snap_full.candles.len());
    println!("ingest_ms_median={ingest_ms:.2}");
    println!("snapshot_20_ms_median={snapshot_20_ms:.2}");
    println!("snapshot_45000_ms_median={snapshot_full_ms:.2}");
    println!("json_20_ms_median={json_20_ms:.2}");
    println!("json_45000_ms_median={json_full_ms:.2}");
    println!("snapshot_es_nq_alternate_ms_median={snapshot_after_time_advance_ms:.2}");
    println!("engine_clone_ms_median={clone_ms:.2}");
}
