use flow_core::engine::{AnalyticsEngine, EngineConfig};
use flow_core::sample::generate_sample;

#[test]
fn historical_sample_replay_matches_live_incremental_updates() {
    let tape = generate_sample();
    let split = tape.events.len() * 3 / 4;

    let mut historical = AnalyticsEngine::new(EngineConfig::default());
    historical.on_events(&tape.events);
    let hist = historical.snapshot("ES", 120).unwrap();

    let mut live = AnalyticsEngine::new(EngineConfig::default());
    live.on_events(&tape.events[..split]);
    let mid = live.snapshot("ES", 120).unwrap();
    assert!(!mid.candles.is_empty());
    live.on_events(&tape.events[split..]);
    let after = live.snapshot("ES", 120).unwrap();

    assert_eq!(hist.candles.len(), after.candles.len());
    assert_eq!(hist.cvd, after.cvd);
    assert_eq!(
        hist.volume_profile.total_volume,
        after.volume_profile.total_volume
    );
    assert!((hist.volume_profile.poc - after.volume_profile.poc).abs() < 1e-9);
    assert_eq!(hist.sweeps.len(), after.sweeps.len());
    assert_eq!(hist.sweep_absorptions.len(), after.sweep_absorptions.len());
    assert_eq!(hist.gex.levels.len(), after.gex.levels.len());
    assert!(after.candles.len() >= mid.candles.len());
    assert_eq!(hist.schema_version, after.schema_version);
    let last = after.candles.last().expect("sample candle");
    assert!(!last.footprint.levels().is_empty());
    assert_eq!(last.footprint.levels().len(), last.footprint.rows().len());
    assert_eq!(last.footprint.cells.len(), last.footprint.rows().len());
    assert!(last.min_delta <= last.delta && last.delta <= last.max_delta);
}
