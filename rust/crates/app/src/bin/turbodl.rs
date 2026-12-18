//! `turbodl`: the command line (`turbodl_cli`). A console program, so shells wait for it and get its output and
//! exit code; it reaches the app through `api.json` and its local jobs API.

fn main() {
    std::process::exit(turbodl_cli::process::main());
}
