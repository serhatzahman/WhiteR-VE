//! Descriptions of a cluster in files.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::Args;
use whiter_iac::{Document, Plan};

use crate::Session;
use crate::output::{Format, confirm, note, say};

#[derive(Args)]
pub struct DescriptionArgs {
    /// File or directory with files that end in .yaml, .yml, or .json. `-` reads the standard
    /// input. Can be given several times.
    #[arg(long = "file", short, required = true)]
    files: Vec<PathBuf>,
}

#[derive(Args)]
pub struct ApplyArgs {
    #[command(flatten)]
    description: DescriptionArgs,
    /// Do not ask.
    #[arg(long)]
    yes: bool,
    /// Also do what destroys data that the description still wants, such as creating a workload
    /// again because its template has changed.
    #[arg(long)]
    allow_data_loss: bool,
}

fn files_in(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.is_dir() {
        return Ok(vec![path.to_owned()]);
    }
    let mut files = BTreeSet::new();
    for entry in std::fs::read_dir(path)? {
        let file = entry?.path();
        let extension = file.extension().and_then(|extension| extension.to_str());
        if matches!(extension, Some("yaml" | "yml" | "json")) {
            files.insert(file);
        }
    }
    if files.is_empty() {
        bail!("there are no descriptions in {}", path.display());
    }
    Ok(files.into_iter().collect())
}

impl DescriptionArgs {
    fn read(&self) -> Result<Document> {
        let mut document = Document::default();
        for path in &self.files {
            if path.as_os_str() == "-" {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                document.merge(Document::parse(&text)?)?;
                continue;
            }
            for file in files_in(path)? {
                let name = file.display();
                let text = std::fs::read_to_string(&file)
                    .with_context(|| format!("failed to read {name}"))?;
                let more = Document::parse(&text).with_context(|| format!("in {name}"))?;
                document.merge(more).with_context(|| format!("in {name}"))?;
            }
        }
        Ok(document)
    }
}

fn show(format: Format, plan: &Plan) -> Result<()> {
    if format == Format::Json {
        return format.show(&plan.summary());
    }
    for step in &plan.steps {
        let warning = if step.loses_data() {
            "  (DATA WILL BE LOST)"
        } else {
            ""
        };
        say(&format!(
            "{:<8} {}{warning}",
            step.action.as_str(),
            step.what
        ))?;
        for detail in &step.details {
            say(&format!("         - {detail}"))?;
        }
    }
    let count = plan.steps.len();
    say(&format!(
        "{count} to change, {} as described.",
        plan.unchanged
    ))
}

pub async fn plan(session: &Session, args: &DescriptionArgs) -> Result<()> {
    let plan = Plan::new(&session.client, &args.read()?).await?;
    show(session.format, &plan)
}

pub async fn apply(session: &Session, args: &ApplyArgs) -> Result<()> {
    let plan = Plan::new(&session.client, &args.description.read()?).await?;
    show(session.format, &plan)?;
    if plan.steps.is_empty() {
        return Ok(());
    }
    if !args.allow_data_loss && plan.steps.iter().any(|step| step.loses_data()) {
        bail!("this would destroy data, which needs --allow-data-loss");
    }
    confirm("Do this?", args.yes)?;
    let keep_key = |what: &str, key: &str| {
        note(&format!(
            "Keep this recovery key of {what} in a safe place. It is shown only once: {key}"
        ));
    };
    whiter_iac::apply(session.context(), &plan, args.allow_data_loss, keep_key).await?;
    note("Done.");
    Ok(())
}

/// Describes existing workloads, so that they can be managed with files from then on.
pub async fn export(session: &Session, vmids: &[u32]) -> Result<()> {
    let mut found = session.client.list_workloads().await?;
    if let Some(vmid) = vmids
        .iter()
        .find(|vmid| !found.iter().any(|w| w.vmid == **vmid))
    {
        bail!("there is no workload {vmid}");
    }
    found.retain(|workload| vmids.is_empty() || vmids.contains(&workload.vmid));
    let document = Document::describe(&found)?;
    match session.format {
        Format::Json => session.format.show(&document),
        Format::Text => crate::output::write(&serde_yaml_ng::to_string(&document)?),
    }
}
