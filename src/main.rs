use clap::Parser;

fn main() {
    let cli = eightcontrol::cli::Cli::parse();
    if let Err(e) = eightcontrol::cli::run(cli) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
