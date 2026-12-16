fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    let alternate = first.as_deref() == Some("--alternate");
    let endpoint = (if alternate { args.next() } else { first })
        .unwrap_or_else(|| format!(r"\\.\pipe\game-driver-{}", std::process::id()));
    let driver = if alternate {
        driver_mock::MockDriver::alternate()
    } else {
        driver_mock::MockDriver::default()
    };
    automation_runtime::serve(&endpoint, driver_dnf::DnfAdapter(driver))
}
