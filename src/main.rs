//! deamon-watch (`dw`): a single-binary resident service manager.

fn main() {
    std::process::exit(dw::entry());
}
