//! Changes to the cluster, which may take long or need the approval of someone else.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use iced::futures::SinkExt;
use iced::futures::channel::mpsc::Sender;
use iced::{Task, stream};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use whiter_client::{ApiRequest, ClientError, Consent, Guarded, NoApproval, WhiteRClient};

use crate::data::Topic;
use crate::dialogs::Dialog;
use crate::i18n::Translator;

/// How long someone else has time to approve something.
const CONSENT: Consent = Consent {
    wait: Duration::from_secs(15 * 60),
    always: false,
};

#[derive(Debug, Clone)]
pub enum Call {
    Plain(ApiRequest),
    Guarded(Guarded),
    /// Gets a file into the library, unless it is already there.
    Fetch(ApiRequest),
    /// Sends a file of this computer.
    Upload(ApiRequest, PathBuf),
    /// Writes the answer into a file of this computer.
    Save(ApiRequest, PathBuf),
}

/// Something in the answer that is never shown again.
#[derive(Debug, Clone)]
pub struct Reveal {
    /// Key of the text that explains it.
    pub about: &'static str,
    pub field: &'static str,
    /// What comes afterwards.
    pub next: Option<Dialog>,
}

/// Says in a few words what the answer means.
pub type Summary = fn(&Translator, &Value) -> String;

/// A question that needs an answer of the server first.
pub type Ask = Arc<dyn Fn(&Value) -> Option<Dialog> + Send + Sync>;

/// Steps that belong together. Each one waits for those before it.
#[derive(Clone)]
pub struct Operation {
    pub title: String,
    pub calls: Vec<Call>,
    /// What has changed afterwards.
    pub outdated: Vec<Topic>,
    pub reveal: Option<Reveal>,
    pub summary: Option<Summary>,
    /// Asks about the answer before anything else happens.
    pub ask: Option<Ask>,
    /// Without it, the first failure is the end.
    pub each: Option<Each>,
}

/// Every step is about something else, so that a failure does not keep the others from happening.
#[derive(Debug, Clone)]
pub struct Each {
    pub names: Vec<String>,
    /// Nobody should have to wait until something else has been approved.
    pub is_at_once: bool,
}

impl Operation {
    pub fn new(title: String, call: Call) -> Self {
        Self {
            title,
            calls: vec![call],
            outdated: vec![Topic::Workloads],
            reveal: None,
            summary: None,
            ask: None,
            each: None,
        }
    }

    /// The same for several things. The names say what has failed.
    pub fn each(title: String, steps: Vec<(String, Call)>, is_at_once: bool) -> Self {
        let (names, calls) = steps.into_iter().unzip();
        Self {
            title,
            calls,
            outdated: vec![Topic::Workloads],
            reveal: None,
            summary: None,
            ask: None,
            each: Some(Each { names, is_at_once }),
        }
    }

    #[must_use]
    pub fn outdates(mut self, topics: &[Topic]) -> Self {
        self.outdated.extend(topics);
        self
    }

    #[must_use]
    pub fn reveals(mut self, about: &'static str, field: &'static str) -> Self {
        self.reveal = Some(Reveal {
            about,
            field,
            next: None,
        });
        self
    }

    #[must_use]
    pub fn asks(mut self, ask: Ask) -> Self {
        self.ask = Some(ask);
        self
    }

    /// Runs after the other steps.
    #[must_use]
    pub fn then(mut self, call: Call) -> Self {
        self.calls.push(call);
        self
    }

    #[must_use]
    pub fn summed_up(mut self, summary: Summary) -> Self {
        self.summary = Some(summary);
        self
    }
}

impl std::fmt::Debug for Operation {
    /// The calls can contain secrets.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Operation({})", self.title)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// Share between 0 and 1, if it is known, and the task on the server.
    Working(Option<f32>, Option<Uuid>),
    /// Someone else has to agree.
    AwaitsApproval,
    Done(Value),
    Failed(String),
    NotApproved(NoApproval),
    /// The login is not valid any more.
    LoggedOut,
}

impl Progress {
    pub fn is_final(&self) -> bool {
        !matches!(self, Self::Working(..) | Self::AwaitsApproval)
    }
}

/// Runs in the background, and tells `notify` about it.
pub fn run<M: Send + 'static>(
    client: WhiteRClient,
    calls: Vec<Call>,
    each: Option<Each>,
    notify: impl Fn(Progress) -> M + Send + 'static,
) -> Task<M> {
    let progress = stream::channel(64, async move |mut output: Sender<Progress>| {
        let result = match &each {
            Some(each) => run_each(&client, calls, each, &mut output).await,
            None => run_all(&client, calls, &mut output).await,
        };
        let last = match result {
            Ok(answer) => Progress::Done(answer),
            Err(ClientError::Rejected { status: 401, .. }) => Progress::LoggedOut,
            Err(ClientError::NotApproved { reason, .. }) => Progress::NotApproved(reason),
            Err(err) => Progress::Failed(err.explain()),
        };
        let _ = output.send(last).await;
    });
    Task::run(progress, notify)
}

pub async fn run_all(
    client: &WhiteRClient,
    calls: Vec<Call>,
    output: &mut Sender<Progress>,
) -> Result<Value, ClientError> {
    let mut last = Value::Null;
    for call in calls {
        let _ = output.send(Progress::Working(None, None)).await;
        last = run_one(client, call, output, (0.0, 1.0)).await?;
    }
    Ok(last)
}

/// Goes on after a failure, and says in the end what has failed.
async fn run_each(
    client: &WhiteRClient,
    calls: Vec<Call>,
    each: &Each,
    output: &mut Sender<Progress>,
) -> Result<Value, ClientError> {
    let count = calls.len().max(1) as f32;
    let mut results = Vec::new();
    if each.is_at_once {
        let _ = output.send(Progress::Working(None, None)).await;
        let calls = calls.into_iter().map(|call| {
            let mut output = output.clone();
            async move { run_one(client, call, &mut output, (0.0, 1.0)).await }
        });
        results = futures_util::future::join_all(calls).await;
    } else {
        for (index, call) in calls.into_iter().enumerate() {
            let begin = index as f32 / count;
            let _ = output.send(Progress::Working(Some(begin), None)).await;
            results.push(run_one(client, call, output, (begin, 1.0 / count)).await);
        }
    }
    let mut failures = Vec::new();
    for (name, result) in each.names.iter().zip(results) {
        match result {
            Ok(_) => {}
            Err(err) if err.is_logged_out() => return Err(err),
            Err(err) => failures.push(format!("{name}: {}", err.explain())),
        }
    }
    if failures.is_empty() {
        Ok(Value::Null)
    } else {
        Err(ClientError::Profile(failures.join("\n")))
    }
}

/// `span` is the part of the whole progress that belongs to it, as its beginning and length.
async fn run_one(
    client: &WhiteRClient,
    call: Call,
    output: &mut Sender<Progress>,
    span: (f32, f32),
) -> Result<Value, ClientError> {
    let answer = match call {
        Call::Plain(request) => client.call(&request).await?,
        Call::Fetch(request) => match client.call(&request).await {
            Err(ClientError::Rejected { status: 409, .. }) => Value::Null,
            answer => answer?,
        },
        Call::Guarded(guarded) => {
            let mut asked = output.clone();
            let answer = client.call_guarded(&guarded, CONSENT, |_| {
                let _ = asked.try_send(Progress::AwaitsApproval);
            });
            answer.await?
        }
        Call::Upload(request, path) => {
            let file = tokio::fs::File::open(&path).await;
            let file = file.map_err(|err| file_error(&path, &err))?;
            client.upload(&request, file.into()).await?
        }
        Call::Save(request, path) => {
            save(client, &request, &path).await?;
            Value::Null
        }
    };
    let mut progress = output.clone();
    let result = client.finish(answer, |task| {
        let share = (task.total_bytes > 0)
            .then(|| crate::ui::share(task.done_bytes as f64, task.total_bytes as f64))
            .map(|share| span.0 + share * span.1);
        // The next one is just as good if nobody has read the last one.
        let _ = progress.try_send(Progress::Working(share, Some(task.id)));
    });
    result.await
}

async fn save(
    client: &WhiteRClient,
    request: &ApiRequest,
    path: &PathBuf,
) -> Result<(), ClientError> {
    let mut content = client.download(request).await?.bytes_stream();
    let mut options = tokio::fs::OpenOptions::new();
    // Nothing that exists is overwritten.
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(path).await;
    let mut file = file.map_err(|err| file_error(path, &err))?;
    while let Some(part) = content.next().await {
        let written = file.write_all(&part?).await;
        written.map_err(|err| file_error(path, &err))?;
    }
    file.sync_all().await.map_err(|err| file_error(path, &err))
}

fn file_error(path: &std::path::Path, err: &std::io::Error) -> ClientError {
    ClientError::Profile(format!("{}: {err}", path.display()))
}
