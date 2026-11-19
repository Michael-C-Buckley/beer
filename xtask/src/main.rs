use std::{
  env::{self, VarError},
  error::Error,
  fs,
  path::{Path, PathBuf},
};

use beer_cli::Cli;
use caress::{Shell, man};
use jiff::{Timestamp, tz::TimeZone};
use pound::Parse;

const DEFAULT_OUTPUT: &str = "target/generated";
const SHELLS: &[(&str, Shell)] = &[
  ("beer.bash", Shell::Bash),
  ("_beer", Shell::Zsh),
  ("beer.fish", Shell::Fish),
  ("beer.nu", Shell::Nu),
  ("beer.elv", Shell::Elvish),
  ("beer.ps1", Shell::PowerShell),
];

/// Generate Beer’s build-time assets.
#[derive(Parse)]
#[pound(name = "xtask")]
enum Task {
  /// Generate shell completions and the CLI manual page.
  Generate {
    /// Output directory.
    #[pound(default = { DEFAULT_OUTPUT })]
    output: PathBuf,
  },
}

fn main() -> Result<(), Box<dyn Error>> {
  match Task::parse() {
    Task::Generate { output } => generate(&output),
  }
}

fn generate(output: &Path) -> Result<(), Box<dyn Error>> {
  let date = man_date()?;
  let pages = man::pages(Cli::SPEC, &date);
  let completion_dir = output.join("completions");
  let man_dir = output.join("man");
  fs::create_dir_all(&completion_dir)?;
  fs::create_dir_all(&man_dir)?;

  for &(file, shell) in SHELLS {
    fs::write(completion_dir.join(file), shell.script("beer"))?;
  }

  for page in pages {
    let content = format!(
      "{}.Sh SEE ALSO\n.Xr beer 7 ,\n.Xr beer.toml 5 ,\n.Xr beer-themes 7\n",
      page.content
    );
    fs::write(man_dir.join(page.file_name()), content)?;
  }

  Ok(())
}

fn man_date() -> Result<String, Box<dyn Error>> {
  let timestamp = match env::var("SOURCE_DATE_EPOCH") {
    Ok(value) => Timestamp::from_second(value.parse::<i64>()?)?,
    Err(VarError::NotPresent) => Timestamp::now(),
    Err(error) => return Err(error.into()),
  };
  let date = TimeZone::UTC.to_datetime(timestamp).date();
  Ok(date.strftime("%B %-d, %Y").to_string())
}
