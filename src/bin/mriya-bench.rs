//! Command-line entry point for the backend cost benchmark.
//!
//! Three subcommands, deliberately separated by what they can cost:
//!
//! - `validate` reads a campaign file and reports every defect. It never contacts a provider and is
//!   safe to run anywhere.
//! - `report` prices a validated campaign against a price sheet and prints the comparison. It is
//!   equally offline.
//! - `run` performs a paid campaign. It refuses to start unless the operator has set the opt-in
//!   variable and declared the limits in the campaign file, and it stops at the first cleanup
//!   doubt.
//!
//! The paid path is not reachable from any Make aggregate goal or CI job.

use std::{
    io::{self, Write as _},
    process,
};

use camino::Utf8Path;
use cap_std::{
    ambient_authority,
    fs::{File, OpenOptions},
    fs_utf8::Dir,
};
use clap::Parser;
use mriya::bench::{
    billing::load_price_sheet,
    campaign::{CampaignPlan, JsonLinesSink, ScalewayDriver, run_campaign},
    record::OPT_IN_ENV,
    report::{build_report, render},
    validate::{format_complaints, validate_str},
};

/// Top-level CLI for the benchmark binary.
#[derive(Debug, Parser)]
#[command(
    name = "mriya-bench",
    about = "Measure backend cost per completed build and test workload",
    arg_required_else_help = true
)]
enum Cli {
    /// Check a campaign file against the benchmark protocol without spending.
    Validate(ValidateArgs),
    /// Price a validated campaign against a dated price sheet.
    Report(ReportArgs),
    /// Run a paid campaign. Refuses unless explicitly enabled by the operator.
    Run(RunArgs),
}

/// Arguments for `mriya-bench validate`.
#[derive(Debug, Parser)]
struct ValidateArgs {
    /// Campaign file to check.
    records: String,
}

/// Arguments for `mriya-bench report`.
#[derive(Debug, Parser)]
struct ReportArgs {
    /// Campaign files to price, one per provider or campaign.
    #[arg(required = true, num_args = 1..)]
    records: Vec<String>,
    /// Price sheet to price them with.
    #[arg(long, value_name = "PATH")]
    price_sheet: String,
}

/// Arguments for `mriya-bench run`.
#[derive(Debug, Parser)]
struct RunArgs {
    /// Campaign plan to execute.
    #[arg(long, value_name = "PATH")]
    campaign: String,
    /// Where results are appended, as JSON Lines.
    #[arg(long, value_name = "PATH")]
    out: String,
}

fn main() {
    let exit_code = match Cli::parse() {
        Cli::Validate(args) => exec_validate(&args),
        Cli::Report(args) => exec_report(&args),
        Cli::Run(args) => exec_run(&args),
    };
    process::exit(exit_code);
}

/// Runs `validate`, printing every complaint it finds.
///
/// # Examples
///
/// Running it against a valid campaign prints one line and exits zero, while a
/// defective one prints one line per defect and exits one.
fn exec_validate(args: &ValidateArgs) -> i32 {
    let records_text = match read_text(OutputPath(&args.records)) {
        Ok(contents) => contents,
        Err(message) => {
            report(Message(&message));
            return 1;
        }
    };
    match validate_str(&records_text) {
        Ok(campaign) => {
            say(Message(&format!(
                "{}: {} runs, {} phases, {} campaign header",
                campaign.id(),
                campaign.runs.len(),
                campaign.phases.len(),
                1
            )));
            0
        }
        Err(complaints) => {
            report(Message(&format_complaints(&complaints)));
            1
        }
    }
}

/// Reads and validates one campaign file for the report command.
fn read_campaign(path: &str) -> Result<mriya::bench::validate::Campaign, String> {
    let text = read_text(OutputPath(path))?;
    validate_str(&text).map_err(|complaints| format_complaints(&complaints))
}

/// Runs `report`, printing the priced comparison.
fn exec_report(args: &ReportArgs) -> i32 {
    let mut campaigns = Vec::new();
    for path in &args.records {
        match read_campaign(path) {
            Ok(campaign) => campaigns.push(campaign),
            Err(message) => {
                report(Message(&message));
                return 1;
            }
        }
    }
    let campaign = match mriya::bench::report::merge_campaigns(&campaigns) {
        Ok(campaign) => campaign,
        Err(err) => {
            report(Message(&err.to_string()));
            return 1;
        }
    };
    let sheet_text = match read_text(OutputPath(&args.price_sheet)) {
        Ok(contents) => contents,
        Err(message) => {
            report(Message(&message));
            return 1;
        }
    };
    let sheet = match load_price_sheet(&sheet_text) {
        Ok(sheet) => sheet,
        Err(err) => {
            report(Message(&err.to_string()));
            return 1;
        }
    };
    match build_report(&campaign, &sheet) {
        Ok(report) => {
            say(Message(&render(&report)));
            i32::from(!report.comparability_problems.is_empty())
        }
        Err(err) => {
            report(Message(&err.to_string()));
            1
        }
    }
}

/// Runs a paid campaign through the real Scaleway driver.
///
/// The opt-in is read from the process environment and passed explicitly, so
/// the policy is visible at the call site rather than hidden inside the driver.
fn exec_run(args: &RunArgs) -> i32 { exec_run_with(args, &mockable::DefaultEnv) }

/// Runs a paid campaign, reading the opt-in through `env`.
///
/// Split from [`exec_run`] so both permission outcomes can be tested without
/// mutating the process environment. Every refusal below happens before a
/// driver is built, so the test never needs provider credentials.
fn exec_run_with(args: &RunArgs, env: &impl mockable::Env) -> i32 {
    match execute_paid_run(args, env) {
        Ok(message) => {
            say(Message(&message));
            0
        }
        Err(message) => {
            report(Message(&message));
            1
        }
    }
}

/// Runs the paid path, returning the success message or the refusal.
///
/// Every refusal before the driver is built happens before any credential is
/// read, so a misconfigured campaign is reported without provider access.
fn execute_paid_run(args: &RunArgs, env: &impl mockable::Env) -> Result<String, String> {
    let plan = CampaignPlan::from_toml(&read_text(OutputPath(&args.campaign))?)?;
    if let Some(path) = plan.price_sheet.as_deref() {
        let sheet = load_price_sheet(&read_text(OutputPath(path))?)
            .map_err(|err| format!("price sheet: {err}"))?;
        plan.check_estimates(&sheet)
            .map_err(|err| err.to_string())?;
    }
    // The opt-in is checked before the driver is built, so a refusal never
    // depends on credentials being present. An operator who has not enabled
    // paid runs should not have to configure a provider to be told so.
    let opt_in = paid_run_opt_in(env);
    mriya::bench::campaign::require_opt_in(opt_in.as_deref()).map_err(|err| err.to_string())?;
    // Checking the destination before the driver means an operator with a
    // stale output file is told so without needing provider credentials.
    //
    // The claim is taken before the check and held through the final flush, so
    // two campaigns with different identifiers cannot both pass the check and
    // write a header each.
    let _claim = OutputClaim::acquire(OutputPath(&args.out))?;
    require_empty(OutputPath(&args.out))?;
    let driver = ScalewayDriver::from_env()?;
    // A campaign file begins with exactly one header, so appending a second
    // campaign would produce a file the validator rejects. Never truncate an
    // existing record set.
    let file = open_append(OutputPath(&args.out))?;
    let mut sink = JsonLinesSink::new(io::BufWriter::new(file));
    run_campaign(&plan, opt_in.as_deref(), &driver, &mut sink).map_err(|err| err.to_string())?;
    Ok(format!(
        "campaign {} completed; records appended to {}",
        plan.campaign_id, args.out
    ))
}

/// Returns the paid-run opt-in as the operator set it.
///
/// Reading it through [`mockable::Env`] lets both permission outcomes be
/// tested without mutating the process environment; the entry point supplies
/// [`mockable::DefaultEnv`].
fn paid_run_opt_in(env: &impl mockable::Env) -> Option<String> { env.string(OPT_IN_ENV) }

/// A filesystem path supplied by the operator.
#[derive(Clone, Copy, Debug)]
struct OutputPath<'a>(&'a str);

/// One line of operator-facing output.
#[derive(Clone, Copy, Debug)]
struct Message<'a>(&'a str);

/// Reads a UTF-8 file through a capability handle on its parent directory.
///
/// The binary must be able to read a path the operator names, but it should not
/// reach the rest of the filesystem through the ambient working directory, so
/// the handle is rooted at the file's own parent.
fn read_text(path: OutputPath<'_>) -> Result<String, String> {
    let rendered = path.0;
    let (directory, name) =
        parent_handle(path).map_err(|err| format!("cannot read {rendered}: {err}"))?;
    directory
        .read_to_string(name)
        .map_err(|err| format!("cannot read {rendered}: {err}"))
}

/// Rejects an output path that already holds records.
///
/// An absent file is fine, and so is an empty one; anything else would mix two
/// campaigns under two headers in one file.
fn require_empty(path: OutputPath<'_>) -> Result<(), String> {
    let rendered = path.0;
    // A missing parent is reported by the open, which has a better message.
    let Ok((directory, name)) = parent_handle(path) else {
        return Ok(());
    };
    // A missing file is fine. Any other read failure is not: a file whose
    // contents cannot be decoded must not be appended to, because neither the
    // validator nor the report could read the result.
    let existing = match directory.read_to_string(&name) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!(
                "cannot inspect {rendered}: {err}; pass a new path rather than appending to a file \
                 that cannot be read"
            ));
        }
    };
    if existing.trim().is_empty() {
        return Ok(());
    }
    Err(format!(
        "{rendered} already holds records; pass a new path or move the existing file, because a \
         campaign file must begin with exactly one header"
    ))
}

/// Opens a file for appending, creating it when absent.
fn open_append(path: OutputPath<'_>) -> Result<File, String> {
    let rendered = path.0;
    let (directory, name) = parent_handle(path)?;
    let options = {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        options
    };
    directory
        .as_ref()
        .open_with(&name, &options)
        .map_err(|err| format!("cannot open {rendered}: {err}"))
}

/// Returns a capability handle on `path`'s parent and the file's own name.
fn parent_handle(path: OutputPath<'_>) -> Result<(Dir, String), String> {
    let rendered = path.0;
    let parsed = Utf8Path::new(rendered);
    let name = parsed
        .file_name()
        .ok_or_else(|| format!("{rendered} names no file"))?
        .to_owned();
    let parent = parsed
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    let directory = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|err| format!("cannot open {parent}: {err}"))?;
    Ok((directory, name))
}

/// Writes one line to standard output, ignoring a closed stream.
fn say(message: Message<'_>) { writeln!(io::stdout(), "{}", message.0).ok(); }

/// Writes one line to standard error, ignoring a closed stream.
fn report(message: Message<'_>) { writeln!(io::stderr(), "{}", message.0).ok(); }

/// An exclusive claim on one output path, held for the life of a paid run.
#[derive(Debug)]
struct OutputClaim {
    /// Directory holding the claim file.
    directory: Dir,
    /// Name of the claim file.
    name: String,
}

impl OutputClaim {
    /// Claims `output` by creating `<output>.lock` exclusively.
    ///
    /// The claim is a separate file so the output itself can be appended to
    /// normally. A leftover claim means a previous run did not finish; the
    /// error says so rather than guessing that it is stale.
    ///
    /// # Errors
    ///
    /// Returns a message when another run holds the claim, or when the claim
    /// file cannot be created.
    fn acquire(output: OutputPath<'_>) -> Result<Self, String> {
        let output_path = output.0;
        let claim_path = format!("{output_path}.lock");
        let (directory, name) = parent_handle(OutputPath(&claim_path))?;
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        match directory.as_ref().open_with(&name, &options) {
            Ok(_) => Ok(Self { directory, name }),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
                "{output_path} is claimed by a run that did not finish; move {claim_path} aside \
                 and retry"
            )),
            Err(err) => Err(format!("cannot claim {output_path}: {err}")),
        }
    }
}

impl Drop for OutputClaim {
    fn drop(&mut self) { self.directory.remove_file(&self.name).ok(); }
}

#[cfg(test)]
#[path = "mriya_bench_support/tests.rs"]
mod tests;
