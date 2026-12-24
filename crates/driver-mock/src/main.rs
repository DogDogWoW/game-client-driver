fn main() -> std::io::Result<()> {
    let mut alternate = false;
    let mut args = std::env::args().skip(1);
    let endpoint = loop {
        match args.next() {
            Some(arg) if arg == "--alternate" => alternate = true,
            Some(arg) if arg.starts_with("--") => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Expected [--alternate] [endpoint]",
                ))
            }
            Some(arg) => break arg,
            None => break format!(r"\\.\pipe\game-driver-{}", std::process::id()),
        }
    };
    if args.next().is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected at most one endpoint",
        ));
    }
    let driver = if alternate {
        driver_mock::MockDriver::alternate()
    } else {
        driver_mock::MockDriver::default()
    };
    automation_runtime::serve(&endpoint, driver.with_modules())
}
