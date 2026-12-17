use iqunix_desktop::ui::{run, ThemeMode, UiOptions};
use std::path::PathBuf;

fn usage() -> &'static str {
    "IQUNIX Drive desktop\n\
     \n\
     USAGE:\n\
       iqunix-desktop [OPTIONS]\n\
     \n\
     OPTIONS:\n\
       --demo                Use the isolated simulated keyboard (never touches USB)\n\
       --offline             Start disconnected to preview reconnect / offline draft\n\
       --screen <mapping|lighting|backups>\n\
       --theme <auto|light|dark>\n\
       --snapshot <PATH>     Render one frame to a PNG file and exit\n\
       --width <PX>          Window width (default 1320)\n\
       --height <PX>         Window height (default 800)\n\
       --reduce-motion       Disable breathing preview animation\n\
       --animate             Keep animations running while taking a snapshot\n\
       --mock-dir <PATH>     Override the isolated mock data directory\n\
       -h, --help            Show this help\n"
}

fn parse_screen(value: &str) -> Result<i32, String> {
    match value {
        "mapping" | "0" => Ok(0),
        "lighting" | "1" => Ok(1),
        "backups" | "history" | "2" => Ok(2),
        _ => Err(format!("unknown screen: {value}")),
    }
}

fn parse_theme(value: &str) -> Result<ThemeMode, String> {
    match value {
        "auto" | "system" => Ok(ThemeMode::Auto),
        "light" => Ok(ThemeMode::Light),
        "dark" => Ok(ThemeMode::Dark),
        _ => Err(format!("unknown theme: {value}")),
    }
}

fn parse_args() -> Result<Option<UiOptions>, String> {
    let mut opts = UiOptions {
        demo: false,
        offline: false,
        screen: 0,
        theme: ThemeMode::Auto,
        width: 1320.0,
        height: 800.0,
        snapshot: None,
        reduce_motion: false,
        animate: false,
        mock_dir: None,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut take = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match arg {
            "-h" | "--help" => {
                print!("{}", usage());
                return Ok(None);
            }
            "--demo" => opts.demo = true,
            "--offline" => {
                opts.offline = true;
                opts.demo = true;
            }
            "--screen" => {
                let v = take("--screen")?;
                opts.screen = parse_screen(&v)?;
            }
            "--theme" => {
                let v = take("--theme")?;
                opts.theme = parse_theme(&v)?;
            }
            "--snapshot" => {
                let v = take("--snapshot")?;
                opts.snapshot = Some(PathBuf::from(v));
            }
            "--width" => {
                let v = take("--width")?;
                opts.width = v
                    .parse::<f32>()
                    .map_err(|_| format!("invalid width: {v}"))?
                    .clamp(360.0, 4096.0);
            }
            "--height" => {
                let v = take("--height")?;
                opts.height = v
                    .parse::<f32>()
                    .map_err(|_| format!("invalid height: {v}"))?
                    .clamp(320.0, 4096.0);
            }
            "--reduce-motion" => opts.reduce_motion = true,
            "--animate" => opts.animate = true,
            "--mock-dir" => {
                let v = take("--mock-dir")?;
                opts.mock_dir = Some(PathBuf::from(v));
            }
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }
    Ok(Some(opts))
}

fn main() {
    let options = match parse_args() {
        Ok(Some(o)) => o,
        Ok(None) => return,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage());
            std::process::exit(2);
        }
    };
    if let Err(e) = run(options) {
        eprintln!("iqunix-desktop: {e:#}");
        std::process::exit(1);
    }
}
