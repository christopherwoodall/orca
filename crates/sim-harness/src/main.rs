fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("help");
    match mode {
        "gen" => {
            let cfg = sim_harness::gen::LteSynthConfig::default();
            let burst = sim_harness::gen::generate_burst(&cfg);
            println!(
                "generated LTE burst: {} samples (4 symbols), CFO {} Hz, SNR {} dB",
                burst.len(),
                cfg.cfo_hz,
                cfg.snr_db
            );
        }
        "replay-benign" => {
            let alerts = sim_harness::replay::run(&sim_harness::replay::benign());
            println!("benign: {} alerts", alerts.len());
            for a in &alerts {
                println!("  {:?}", a);
            }
        }
        "replay-attack" => {
            let alerts = sim_harness::replay::run(&sim_harness::replay::imsi_catcher());
            println!("imsi-catcher: {} alerts", alerts.len());
            for a in &alerts {
                println!("  {:?} {:?} {:?}", a.analyzer, a.severity, a.detail);
            }
        }
        _ => {
            eprintln!("sim-harness — usage:");
            eprintln!("  sim-harness gen             generate a synthetic LTE burst");
            eprintln!("  sim-harness replay-benign   run the benign scenario");
            eprintln!("  sim-harness replay-attack   run the IMSI-catcher attack scenario");
        }
    }
}
