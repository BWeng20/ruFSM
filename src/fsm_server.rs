//! Keeps FSM packages and starts them.\
//! Each start creates a "run": the started session with all sessions that are invoked by it, directly
//! or indirectly. Runs can't send events to each other, except by I/O processors like HTTP.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::actions::ActionWrapper;
use crate::fsm::{start_fsm_with_data, Fsm, ParamPair, SessionId};
use crate::fsm_executor::{FsmExecutor, Run, RunId};
use crate::scxml_reader;
use crate::source_file::{FsmPackage, SourceFile};
#[cfg(feature = "Trace")]
use crate::tracer::TraceMode;

/// Maximal time until a run has to be ended before it's started again.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Number of ended runs that are still listed.
const MAX_ENDED_RUNS: usize = 100;

static RUN_ID_COUNTER: AtomicU32 = AtomicU32::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    Running,
    /// The sessions are cancelled, but some of them are still active.
    Stopping,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInfo {
    pub id: RunId,
    /// Name and version of the package.
    pub package: String,
    pub version: u32,
    /// The session that was started, all others are invoked by it.
    pub session: SessionId,
    pub phase: RunPhase,
}

struct RunEntry {
    run: Arc<Run>,
    package: String,
    version: u32,
    session: SessionId,
}

#[derive(Default)]
struct ServerState {
    /// All versions of the packages by name. The first version is 1.
    packages: BTreeMap<String, Vec<Arc<FsmPackage>>>,
    runs: BTreeMap<RunId, RunEntry>,
}

/// Keeps packages in memory and starts them as often as needed.\
/// All runs use the same I/O processors and custom actions.
pub struct FsmServer {
    executor: FsmExecutor,
    actions: ActionWrapper,
    #[cfg(feature = "Trace")]
    trace: TraceMode,
    state: Mutex<ServerState>,
}

/// A package that was read and can be started.
struct Prepared {
    package: String,
    version: u32,
    fsm: Box<Fsm>,
}

impl FsmServer {
    pub fn new(
        executor: FsmExecutor,
        actions: ActionWrapper,
        #[cfg(feature = "Trace")] trace: TraceMode,
    ) -> FsmServer {
        FsmServer {
            executor,
            actions,
            #[cfg(feature = "Trace")]
            trace,
            state: Mutex::default(),
        }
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
        versions.push(package);
        Ok(versions.len() as u32)
    }

    /// Checks an FSM and all FSMs that are invoked by a fixed "src". Calculated paths and documents
    /// from the web are only known if the FSM is running.
    fn check(&self, file: SourceFile, checked: &mut HashSet<String>, errors: &mut Vec<String>) {
        if !checked.insert(file.unique_name()) {
            return;
        }
        let include_paths = &self.executor.include_paths;
        let fsm = match scxml_reader::parse_from_source_file(file.clone(), include_paths) {
            Ok(fsm) => fsm,
            Err(message) => {
                errors.push(format!("{}: {}", file, message));
                return;
            }
        };
        for state in &fsm.states {
            for invoke in state.invoke.iterator() {
                let src = invoke.src.to_string();
                if src.is_empty() {
                    continue;
                }
                match scxml_reader::find_file(&src, Some(&file), include_paths) {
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

    /// Names and newest versions of all packages.
    pub fn packages(&self) -> Vec<(String, u32)> {
        self.state()
            .packages
            .iter()
            .map(|(name, versions)| (name.clone(), versions.len() as u32))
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
        Ok(self.launch(self.prepare(package, version)?, data))
    }

    fn prepare(&self, name: &str, version: Option<u32>) -> Result<Prepared, String> {
        let (version, package) = {
            let state = self.state();
            let versions = state
                .packages
                .get(name)
                .ok_or_else(|| format!("Unknown package '{}'", name))?;
            let version = version.unwrap_or(versions.len() as u32);
            let package = (version as usize)
                .checked_sub(1)
                .and_then(|index| versions.get(index))
                .ok_or_else(|| format!("Unknown version {} of package '{}'", version, name))?;
            (version, package.clone())
        };
        let main = package.main().to_string();
        let file = SourceFile::main_of(package);
        let mut fsm = scxml_reader::parse_from_source_file(file, &self.executor.include_paths)?;
        fsm.file = Some(main);
        Ok(Prepared {
            package: name.to_string(),
            version,
            fsm,
        })
    }

    fn launch(&self, prepared: Prepared, data: &[ParamPair]) -> RunInfo {
        let run = Arc::new(Run::new(RUN_ID_COUNTER.fetch_add(1, Ordering::Relaxed)));
        let mut executor = self.executor.clone();
        executor.run = Some(run.clone());
        let session = start_fsm_with_data(
            prepared.fsm,
            self.actions.get_copy(),
            Box::new(executor),
            data,
            #[cfg(feature = "Trace")]
            self.trace,
        );
        let entry = RunEntry {
            run,
            package: prepared.package,
            version: prepared.version,
            session: session.session_id,
        };
        let info = self.info(&entry);
        let mut state = self.state();
        state.runs.insert(info.id, entry);
        self.forget_old_runs(&mut state);
        info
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

    /// Stops a run and starts another version of the same package with fresh data.\
    /// Waits until the old run is ended. If the new version can't be started, the old run continues.\
    /// version - The newest one is used if there is no version.
    pub fn restart(
        &self,
        run: RunId,
        version: Option<u32>,
        data: &[ParamPair],
    ) -> Result<RunInfo, String> {
        let package = self
            .state()
            .runs
            .get(&run)
            .map(|entry| entry.package.clone())
            .ok_or_else(|| format!("Unknown run {}", run))?;
        let prepared = self.prepare(&package, version)?;
        self.stop(run)?;
        if !self.executor.wait_for_end(run, STOP_TIMEOUT) {
            return Err(format!(
                "Run {} doesn't end, so nothing was started. Possibly a script is still executed",
                run
            ));
        }
        Ok(self.launch(prepared, data))
    }
}
