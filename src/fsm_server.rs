//! Keeps FSM packages and starts them.\
//! Each start creates a "run": the started session with all sessions that are invoked by it, directly
//! or indirectly. Runs can't send events to each other, except by I/O processors like HTTP.

use std::collections::{BTreeMap, HashSet};
use std::fmt::{Debug, Formatter};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::access_limits::AccessLimits;
use crate::actions::ActionWrapper;
use crate::common::monotonic_time;
use crate::fsm::{check_datamodel, start_fsm_with_data, Event, Fsm, ParamPair, SessionId};
use crate::fsm_executor::{check_session_name, FsmExecutor, Run, RunId};
use crate::scxml_reader;
use crate::source_file::{name_of_file, FsmPackage, SourceFile};
#[cfg(feature = "Trace")]
use crate::tracer::TraceMode;

/// Maximal time until a run has to be ended before it's started again.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Number of ended runs that are still listed.
const MAX_ENDED_RUNS: usize = 100;

static RUN_ID_COUNTER: AtomicU32 = AtomicU32::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "Trace_Records", derive(serde::Serialize))]
#[cfg_attr(feature = "Trace_Records", serde(rename_all = "camelCase"))]
pub enum RunPhase {
    Running,
    /// The sessions are cancelled, but some of them are still active.
    Stopping,
    Ended,
}

/// The newest version of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "Trace_Records", derive(serde::Serialize))]
pub struct PackageInfo {
    pub name: String,
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "Trace_Records", derive(serde::Serialize))]
pub struct RunInfo {
    #[cfg_attr(feature = "Trace_Records", serde(rename = "run"))]
    pub id: RunId,
    /// The name if one was specified, see [start_with_name](FsmServer::start_with_name).
    #[cfg_attr(
        feature = "Trace_Records",
        serde(skip_serializing_if = "Option::is_none")
    )]
    pub name: Option<String>,
    /// Name and version of the package.
    pub package: String,
    pub version: u32,
    /// The session that was started, all others are invoked by it.
    pub session: SessionId,
    pub phase: RunPhase,
}

struct RunEntry {
    run: Arc<Run>,
    name: Option<String>,
    package: String,
    version: u32,
    session: SessionId,
}

/// Content of a version.
#[derive(Clone)]
enum Source {
    Package(Arc<FsmPackage>),
    /// Path or URL, is read with each start.
    Document(String),
}

#[derive(Default)]
struct ServerState {
    /// All versions of the packages by name. The first version is 1.
    packages: BTreeMap<String, Vec<Source>>,
    /// Number of runs that are currently stopped to start them again.
    restarts: u32,
    runs: BTreeMap<RunId, RunEntry>,
}

/// Gets the result of [FsmServer::begin_restart].
pub type RestartCallback = Box<dyn FnOnce(Result<RunInfo, String>) + Send>;

/// Waits for the end of the old run.
struct PendingRestart {
    run: RunId,
    prepared: Prepared,
    name: Option<String>,
    data: Vec<ParamPair>,
    /// Time when the waiting is given up.
    end: Duration,
    callback: RestartCallback,
}

/// Keeps packages in memory and starts them as often as needed.\
/// All runs use the same I/O processors and custom actions.\
/// Uploaded FSMs can only use what is allowed by the [AccessLimits], the ones of
/// [add_document](Self::add_document) can use everything.
pub struct FsmServer {
    executor: FsmExecutor,
    upload_limits: AccessLimits,
    actions: ActionWrapper,
    #[cfg(feature = "Trace")]
    trace: TraceMode,
    state: Mutex<ServerState>,
    /// Locked while a run with a name is started, as names must be unique.
    names: Mutex<()>,
    pending_restarts: Mutex<Vec<PendingRestart>>,
}

impl Debug for FsmServer {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsmServer").finish_non_exhaustive()
    }
}

/// A package that was read and can be started.
struct Prepared {
    package: String,
    version: u32,
    /// Used in addresses if no other name is specified.
    session_name: String,
    fsm: Box<Fsm>,
    limits: AccessLimits,
}

impl FsmServer {
    /// Uploaded FSMs have [strict](AccessLimits::strict) limits, see
    /// [with_upload_limits](Self::with_upload_limits).
    pub fn new(
        executor: FsmExecutor,
        actions: ActionWrapper,
        #[cfg(feature = "Trace")] trace: TraceMode,
    ) -> FsmServer {
        FsmServer {
            executor,
            upload_limits: AccessLimits::strict(),
            actions,
            #[cfg(feature = "Trace")]
            trace,
            state: Mutex::default(),
            names: Mutex::default(),
            pending_restarts: Mutex::default(),
        }
    }

    /// Sets what uploaded FSMs and all FSMs invoked by them can use.
    pub fn with_upload_limits(mut self, limits: AccessLimits) -> FsmServer {
        self.upload_limits = limits;
        self
    }

    fn state(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap()
    }

    /// Checks a package and adds it as new version. Nothing is started.\
    /// Older versions are kept, as they are possibly still used.\
    /// Returns the version or all errors.
    pub fn upload(&self, name: &str, package: FsmPackage) -> Result<u32, Vec<String>> {
        if name.is_empty() {
            return Err(vec!["The package needs a name".to_string()]);
        }
        let package = Arc::new(package);
        let mut errors = Vec::new();
        self.check(
            SourceFile::main_of(package.clone()),
            &mut HashSet::new(),
            &mut errors,
        );
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut state = self.state();
        let versions = state.packages.entry(name.to_string()).or_default();
        versions.push(Source::Package(package));
        Ok(versions.len() as u32)
    }

    /// Adds a local file or a document from the web, the name of the package is the same as the uri.
    /// It's read each time it is started, so modifications are considered.
    pub fn add_document(&self, uri: &str) {
        self.state()
            .packages
            .entry(uri.to_string())
            .or_insert_with(|| vec![Source::Document(uri.to_string())]);
    }

    /// Checks an FSM and all FSMs that are invoked by a fixed "src". Calculated paths and documents
    /// from the web are only known if the FSM is running.
    fn check(&self, file: SourceFile, checked: &mut HashSet<String>, errors: &mut Vec<String>) {
        if !checked.insert(file.unique_name()) {
            return;
        }
        let include_paths = &self.executor.include_paths;
        let limits = &self.upload_limits;
        let fsm = match scxml_reader::parse_with_limits(file.clone(), include_paths, limits) {
            Ok(fsm) => fsm,
            Err(message) => {
                errors.push(format!("{}: {}", file, message));
                return;
            }
        };
        if let Err(message) = check_datamodel(&fsm.datamodel) {
            errors.push(format!("{}: {}", file, message));
        }
        for state in &fsm.states {
            for invoke in state.invoke.iterator() {
                let src = invoke.src.to_string();
                if src.is_empty() {
                    continue;
                }
                match scxml_reader::find_file(&src, Some(&file), include_paths, limits) {
                    Ok(Some(child)) if !child.is_binary() => self.check(child, checked, errors),
                    Ok(Some(child @ SourceFile::Package(..))) => {
                        errors.push(format!("{}: Packages can't contain binary FSMs", child));
                    }
                    Ok(_) => {}
                    Err(message) => {
                        errors.push(format!("{}: State '{}': {}", file, state.name, message));
                    }
                }
            }
        }
    }

    /// All packages.
    pub fn packages(&self) -> Vec<PackageInfo> {
        self.state()
            .packages
            .iter()
            .map(|(name, versions)| PackageInfo {
                name: name.clone(),
                version: versions.len() as u32,
            })
            .collect()
    }

    /// All active runs and the last ended ones.
    pub fn runs(&self) -> Vec<RunInfo> {
        self.state()
            .runs
            .values()
            .map(|entry| self.info(entry))
            .collect()
    }

    fn info(&self, entry: &RunEntry) -> RunInfo {
        RunInfo {
            id: entry.run.id,
            name: entry.name.clone(),
            package: entry.package.clone(),
            version: entry.version,
            session: entry.session,
            phase: if !self.executor.is_active(entry.run.id) {
                RunPhase::Ended
            } else if entry.run.is_stopped() {
                RunPhase::Stopping
            } else {
                RunPhase::Running
            },
        }
    }

    /// Starts a package.\
    /// version - The newest one is used if there is no version.\
    /// data - Initial values for the top-level data of the FSM.
    pub fn start(
        &self,
        package: &str,
        version: Option<u32>,
        data: &[ParamPair],
    ) -> Result<RunInfo, String> {
        self.start_with_name(None, package, version, data)
    }

    /// Starts a package. Other programs can use the name to address the started session, so the same
    /// package can be used several times.\
    /// name - Must not be used by another active session. If there is no name, the name of the
    /// package or of the file is used, this one needs not to be unique.
    pub fn start_with_name(
        &self,
        name: Option<&str>,
        package: &str,
        version: Option<u32>,
        data: &[ParamPair],
    ) -> Result<RunInfo, String> {
        if let Some(name) = name {
            check_session_name(name)?;
        }
        self.launch(self.prepare(package, version)?, name, data)
    }

    fn prepare(&self, name: &str, version: Option<u32>) -> Result<Prepared, String> {
        let (version, source) = {
            let state = self.state();
            let versions = state
                .packages
                .get(name)
                .ok_or_else(|| format!("Unknown package '{}'", name))?;
            let version = version.unwrap_or(versions.len() as u32);
            let source = (version as usize)
                .checked_sub(1)
                .and_then(|index| versions.get(index))
                .ok_or_else(|| format!("Unknown version {} of package '{}'", version, name))?;
            (version, source.clone())
        };
        let mut session_name = name;
        let (fsm, limits) = match source {
            Source::Document(uri) => {
                session_name = name_of_file(name);
                (self.executor.load(&uri)?, AccessLimits::unlimited())
            }
            Source::Package(package) => {
                let main = package.main().to_string();
                let include_paths = &self.executor.include_paths;
                let file = SourceFile::main_of(package);
                let limits = self.upload_limits.clone();
                let mut fsm = scxml_reader::parse_with_limits(file, include_paths, &limits)?;
                fsm.file = Some(main);
                (fsm, limits)
            }
        };
        Ok(Prepared {
            package: name.to_string(),
            version,
            session_name: session_name.to_string(),
            fsm,
            limits,
        })
    }

    /// Returns an error if the name is already used.
    fn launch(
        &self,
        prepared: Prepared,
        name: Option<&str>,
        data: &[ParamPair],
    ) -> Result<RunInfo, String> {
        let _guard = match name {
            None => None,
            Some(name) => {
                let guard = self.names.lock().unwrap();
                let state = self.executor.state.lock().unwrap();
                if state.sessions_by_name(name).next().is_some() {
                    return Err(format!("The name '{}' is already used", name));
                }
                Some(guard)
            }
        };
        let run = Arc::new(Run::new(RUN_ID_COUNTER.fetch_add(1, Ordering::Relaxed)));
        let mut executor = self.executor.clone();
        executor.run = Some(run.clone());
        executor.access_limits = prepared.limits;
        let session = start_fsm_with_data(
            prepared.fsm,
            self.actions.get_copy(),
            Box::new(executor),
            data,
            #[cfg(feature = "Trace")]
            self.trace,
        );
        self.executor
            .set_session_name(session.session_id, name.unwrap_or(&prepared.session_name));
        let entry = RunEntry {
            run,
            name: name.map(str::to_string),
            package: prepared.package,
            version: prepared.version,
            session: session.session_id,
        };
        let info = self.info(&entry);
        let mut state = self.state();
        state.runs.insert(info.id, entry);
        self.forget_old_runs(&mut state);
        Ok(info)
    }

    fn forget_old_runs(&self, state: &mut ServerState) {
        if state.runs.len() <= MAX_ENDED_RUNS {
            return;
        }
        let ended: Vec<RunId> = state
            .runs
            .keys()
            .filter(|id| !self.executor.is_active(**id))
            .copied()
            .collect();
        for id in ended.iter().rev().skip(MAX_ENDED_RUNS) {
            state.runs.remove(id);
        }
    }

    /// Cancels all sessions of a run. Doesn't wait until they are ended.
    pub fn stop(&self, run: RunId) -> Result<(), String> {
        let state = self.state();
        let entry = state
            .runs
            .get(&run)
            .ok_or_else(|| format!("Unknown run {}", run))?;
        if self.executor.stop_run(&entry.run) {
            Ok(())
        } else {
            Err(format!("Run {} is not running", run))
        }
    }

    /// Stops a run and starts another version of the same package with the same name and fresh
    /// data.\
    /// Waits until the old run is ended. If the new version can't be started, the old run continues.\
    /// version - The newest one is used if there is no version.\
    /// Not possible if the sessions have no own threads, see [begin_restart](Self::begin_restart).
    pub fn restart(
        &self,
        run: RunId,
        version: Option<u32>,
        data: &[ParamPair],
    ) -> Result<RunInfo, String> {
        if self.is_host_driven() {
            return Err("The old sessions can't end as long as somebody waits".to_string());
        }
        let (prepared, name) = self.prepare_restart(run, version)?;
        self.state().restarts += 1;
        let result = self.stop(run).and_then(|_| {
            if self.executor.wait_for_end(run, STOP_TIMEOUT) {
                self.launch(prepared, name.as_deref(), data)
            } else {
                Err(not_ended_message(run))
            }
        });
        self.state().restarts -= 1;
        result
    }

    /// Reads the version to start and gets the name of the old run.
    fn prepare_restart(
        &self,
        run: RunId,
        version: Option<u32>,
    ) -> Result<(Prepared, Option<String>), String> {
        let (package, name) = self
            .state()
            .runs
            .get(&run)
            .map(|entry| (entry.package.clone(), entry.name.clone()))
            .ok_or_else(|| format!("Unknown run {}", run))?;
        Ok((self.prepare(&package, version)?, name))
    }

    /// True if the sessions have no own threads, see [HostLoop](crate::host_loop::HostLoop).
    pub fn is_host_driven(&self) -> bool {
        self.executor.has_host_loop()
    }

    /// Same as [restart](Self::restart), but doesn't wait until the old run is ended. The new one is
    /// started by [continue_restarts](Self::continue_restarts).\
    /// callback - Is only called if this method returns no error.
    pub fn begin_restart(
        &self,
        run: RunId,
        version: Option<u32>,
        data: Vec<ParamPair>,
        callback: RestartCallback,
    ) -> Result<(), String> {
        let (prepared, name) = self.prepare_restart(run, version)?;
        self.stop(run)?;
        self.state().restarts += 1;
        self.pending_restarts.lock().unwrap().push(PendingRestart {
            run,
            prepared,
            name,
            data,
            end: monotonic_time().saturating_add(STOP_TIMEOUT),
            callback,
        });
        Ok(())
    }

    /// Starts the new versions of all runs that have ended since
    /// [begin_restart](Self::begin_restart). Has to be called after each
    /// [HostLoop::run](crate::host_loop::HostLoop::run).\
    /// Returns the time until the next call is needed: Zero if the loop has something to do now, None
    /// if there is nothing to wait for.
    pub fn continue_restarts(&self) -> Option<Duration> {
        let now = monotonic_time();
        let (finished, next) = {
            let mut pending = self.pending_restarts.lock().unwrap();
            let (finished, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut *pending)
                .into_iter()
                .partition(|restart| restart.end <= now || !self.executor.is_active(restart.run));
            *pending = waiting;
            (finished, pending.iter().map(|restart| restart.end).min())
        };
        let is_active = !finished.is_empty();
        for restart in finished {
            let result = if self.executor.is_active(restart.run) {
                Err(not_ended_message(restart.run))
            } else {
                self.launch(restart.prepared, restart.name.as_deref(), &restart.data)
            };
            self.state().restarts -= 1;
            (restart.callback)(result);
        }
        if is_active {
            Some(Duration::ZERO)
        } else {
            next.map(|end| end.saturating_sub(now))
        }
    }

    /// Waits until all runs are ended and none of them is started again.
    pub fn wait_for_all(&self) {
        loop {
            self.executor.wait_for_all();
            if self.state().restarts == 0 && !self.executor.has_sessions() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Gets the sender to the started session of the newest run of a package.\
    /// name - The name if the run was started with a name.\
    /// Returns None if there is no such run or if the session has ended.
    pub fn event_sender(&self, package: &str, name: Option<&str>) -> Option<Sender<Box<Event>>> {
        let session = {
            let state = self.state();
            let mut runs = state.runs.values().rev();
            runs.find(|entry| entry.package == package && entry.name.as_deref() == name)?
                .session
        };
        self.executor.get_session_sender(session)
    }
}

fn not_ended_message(run: RunId) -> String {
    format!(
        "Run {} doesn't end, so nothing was started. Possibly a script is still executed",
        run
    )
}
