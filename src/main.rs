mod adapters;
mod application;
mod form_engine;
mod output;

fn main() -> std::process::ExitCode {
    adapters::cli::main()
}
