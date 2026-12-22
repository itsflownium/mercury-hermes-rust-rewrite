fn main() -> Result<(), Box<dyn std::error::Error>> {
    mercury_eval::run(std::env::args_os().skip(1))
}
