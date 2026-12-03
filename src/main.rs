fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match asqueel_migration::cli::main(&argv) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
