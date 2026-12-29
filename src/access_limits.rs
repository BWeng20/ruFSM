//! Limits which files, web addresses and other programs can be used by FSMs.

use std::collections::HashMap;
use std::env;
use std::net::Ipv4Addr;
use std::path::{Component, Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use url::{Host, Url};

use crate::common::ArgOption;
use crate::source_file::SourceFile;

/// Value of the options to allow everything.
const ALL: &str = "all";

/// Option for the folders uploaded FSMs can use, separated like other paths of the system.
pub static ACCESS_FOLDERS_ARGUMENT: ArgOption = ArgOption {
    name: "access:folders",
    with_value: true,
    required: false,
};

/// Option for the web addresses uploaded FSMs can load from, separated by commas or spaces.
pub static ACCESS_WEB_ARGUMENT: ArgOption = ArgOption {
    name: "access:web",
    with_value: true,
    required: false,
};

/// Option for the programs on other computers uploaded FSMs can send events to, separated by commas
/// or spaces.
pub static ACCESS_EVENTS_ARGUMENT: ArgOption = ArgOption {
    name: "access:events",
    with_value: true,
    required: false,
};

#[cfg(not(target_arch = "wasm32"))]
const MAX_REDIRECTS: u32 = 5;

const TCP_SCHEME: &str = "ws://";
const UNIX_SCHEME: &str = "ws+unix://";

/// Encoded characters that a server could use to leave a folder.
const ENCODED_PATH: [&str; 3] = ["%2e", "%2f", "%5c"];

fn has_encoded_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    ENCODED_PATH.iter().any(|encoded| path.contains(encoded))
}

/// All addresses that start with the path are allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WebAddress {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
}

impl WebAddress {
    fn of(url: &Url) -> Result<WebAddress, String> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err("'http://' or 'https://' is expected".to_string());
        }
        let host = url
            .host_str()
            .filter(|_| url.username().is_empty() && url.password().is_none())
            .ok_or("wrong host")?;
        Ok(WebAddress {
            scheme: url.scheme().to_string(),
            host: host.to_string(),
            port: url.port_or_known_default(),
            path: url.path().to_string(),
        })
    }

    fn parse(address: &str) -> Result<WebAddress, String> {
        // This also removes ".." from the path.
        Url::parse(address)
            .map_err(|err| err.to_string())
            .and_then(|url| Self::of(&url))
            .map_err(|message| format!("Illegal web address '{}': {}", address, message))
    }

    fn contains(&self, other: &WebAddress) -> bool {
        if self.scheme != other.scheme || self.host != other.host || self.port != other.port {
            return false;
        }
        if self.path == "/" {
            return true;
        }
        if has_encoded_path(&other.path) {
            return false;
        }
        other.path.strip_prefix(&self.path).is_some_and(|rest| {
            rest.is_empty() || self.path.ends_with('/') || rest.starts_with('/')
        })
    }
}

/// Receiver of events on another computer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EventTarget {
    /// Host and port of a program that uses the SCXML Event I/O Processor.
    Program(String),
    Web(WebAddress),
}

impl EventTarget {
    fn parse(address: &str) -> Result<EventTarget, String> {
        let url =
            Url::parse(address).map_err(|err| format!("Illegal address '{}': {}", address, err))?;
        if url.scheme() != "ws" {
            return WebAddress::of(&url).map(EventTarget::Web).map_err(|_| {
                format!(
                    "Illegal address '{}', 'ws://<host>:<port>' or 'http://<host>/' is expected",
                    address
                )
            });
        }
        match (url.host_str(), url.port_or_known_default()) {
            (Some(host), Some(port))
                if url.path() == "/" && url.query().is_none() && url.username().is_empty() =>
            {
                Ok(EventTarget::Program(format!("{}:{}", host, port)))
            }
            _ => Err(format!(
                "Illegal address '{}', 'ws://<host>:<port>' is expected",
                address
            )),
        }
    }
}

/// What FSMs can use. Files of the own [FsmPackage](crate::source_file::FsmPackage) and of the
/// include paths are always allowed.\
/// CPU time, memory and custom actions are not limited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessLimits {
    /// All are allowed if None. The same for the others.
    folders: Option<Vec<PathBuf>>,
    web: Option<Vec<WebAddress>>,
    events: Option<Vec<EventTarget>>,
}

impl AccessLimits {
    /// Everything is allowed.
    pub fn unlimited() -> AccessLimits {
        AccessLimits {
            folders: None,
            web: None,
            events: None,
        }
    }

    /// Only the own package, the include paths and events to programs on the same computer are
    /// allowed.
    pub fn strict() -> AccessLimits {
        AccessLimits {
            folders: Some(Vec::new()),
            web: Some(Vec::new()),
            events: Some(Vec::new()),
        }
    }

    /// folders - Allowed folders with all sub-folders. None allows all.\
    /// web - Allowed web addresses, e.g. "https://example.com/scripts/". All addresses that start
    /// with it are allowed. None allows all.\
    /// events - Programs on other computers that can receive events, e.g. "ws://example.com:5600" or
    /// "https://example.com/events/". Programs on the same computer are always allowed. None allows
    /// all.\
    /// Returns an error if an address is not valid.
    pub fn new(
        folders: Option<Vec<PathBuf>>,
        web: Option<&[&str]>,
        events: Option<&[&str]>,
    ) -> Result<AccessLimits, String> {
        Ok(AccessLimits {
            folders,
            web: web
                .map(|web| web.iter().map(|a| WebAddress::parse(a)).collect())
                .transpose()?,
            events: events
                .map(|events| events.iter().map(|a| EventTarget::parse(a)).collect())
                .transpose()?,
        })
    }

    /// Reads the limits for uploaded FSMs from the arguments of the program. Without them, the
    /// limits are [strict](Self::strict).
    pub fn from_arguments(
        named_arguments: &HashMap<&'static str, String>,
    ) -> Result<AccessLimits, String> {
        let get = |option: &ArgOption| named_arguments.get(option.name).map_or("", |v| v.trim());
        let split = |option: &ArgOption| -> Option<Vec<&str>> {
            let value = get(option);
            (value != ALL).then(|| {
                value
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|address| !address.is_empty())
                    .collect()
            })
        };
        let folders = get(&ACCESS_FOLDERS_ARGUMENT);
        AccessLimits::new(
            (folders != ALL).then(|| {
                env::split_paths(folders)
                    .filter(|folder| !folder.as_os_str().is_empty())
                    .collect()
            }),
            split(&ACCESS_WEB_ARGUMENT).as_deref(),
            split(&ACCESS_EVENTS_ARGUMENT).as_deref(),
        )
    }

    /// Returns true if the file exists and is allowed. Files outside the allowed folders are not
    /// touched, as this could already contact some other computer.
    pub(crate) fn is_usable(&self, file: &Path, include_paths: &[PathBuf]) -> bool {
        let Some(folders) = &self.folders else {
            return file.exists();
        };
        let mut allowed = folders.iter().chain(include_paths);
        let Some(normalized) = normalize(file) else {
            return false;
        };
        if !allowed
            .clone()
            .any(|folder| normalize(folder).is_some_and(|folder| normalized.starts_with(folder)))
        {
            return false;
        }
        // Links must not lead to other files.
        file.canonicalize().is_ok_and(|real| {
            allowed.any(|folder| {
                folder
                    .canonicalize()
                    .is_ok_and(|folder| real.starts_with(folder))
            })
        })
    }

    /// Finds a file that is allowed, see [SourceFile::resolve].
    pub(crate) fn resolve(
        &self,
        path: &str,
        containing_file: Option<&SourceFile>,
        search_working_directory: bool,
        include_paths: &[PathBuf],
    ) -> Result<SourceFile, String> {
        SourceFile::find(
            path,
            containing_file,
            search_working_directory,
            include_paths,
            |file| self.is_usable(file, include_paths),
        )
        .ok_or_else(|| {
            if self.folders.is_none() {
                format!("Can not resolve {:?}", path)
            } else {
                // Doesn't tell whether the file exists.
                format!(
                    "Can not resolve {:?}, it's missing or not allowed, see option '-{}'",
                    path, ACCESS_FOLDERS_ARGUMENT.name
                )
            }
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_web(&self, url: &Url) -> Result<(), String> {
        let Some(web) = &self.web else {
            return Ok(());
        };
        match WebAddress::of(url) {
            Ok(requested) if web.iter().any(|allowed| allowed.contains(&requested)) => Ok(()),
            _ => Err(format!(
                "'{}' is not allowed, see option '-{}'",
                url, ACCESS_WEB_ARGUMENT.name
            )),
        }
    }

    /// Loads a text from the web. Each redirection is checked too.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load(&self, address: &Url) -> Result<String, String> {
        let is_limited = self.web.is_some();
        let mut config = ureq::config::Config::builder()
            .timeout_connect(Some(Duration::from_secs(if is_limited { 10 } else { 30 })))
            .proxy(None);
        if is_limited {
            config = config
                .max_redirects(0)
                .timeout_recv_response(Some(Duration::from_secs(30)))
                .timeout_recv_body(Some(Duration::from_secs(60)));
        }
        let agent: ureq::Agent = config.build().into();
        let mut url = address.clone();
        for _ in 0..=MAX_REDIRECTS {
            self.check_web(&url)?;
            let mut response = agent
                .get(url.as_str())
                .call()
                .map_err(|err| format!("Failed to download {}. {}", url, err))?;
            let status = response.status();
            if status.is_success() {
                return response
                    .body_mut()
                    .read_to_string()
                    .map_err(|err| format!("Failed to load from {}. {}", url, err));
            }
            let location = response.headers().get("location");
            let Some(location) = location.filter(|_| status.is_redirection()) else {
                return Err(format!("Failed to load from {}. Status {}", url, status));
            };
            url = location
                .to_str()
                .ok()
                .and_then(|location| url.join(location).ok())
                .ok_or_else(|| format!("'{}' leads to an illegal address", url))?;
        }
        Err(format!("'{}' has too many redirections", address))
    }

    /// True if only some programs can receive events.
    pub fn has_event_limits(&self) -> bool {
        self.events.is_some()
    }

    /// Checks if events can be sent to an address like "ws://example.com:5600/light",
    /// "ws+unix:///run/fsm.sock:/light" or "https://example.com/events/".\
    /// Has to be used by Event I/O Processors before they contact another program.
    pub fn check_event_target(&self, address: &str) -> Result<(), String> {
        let is_allowed = match &self.events {
            None => true,
            Some(allowed) => {
                is_local_target(address)
                    || get_event_target(address).is_some_and(|target| {
                        allowed.iter().any(|allowed| match (allowed, &target) {
                            (EventTarget::Web(allowed), EventTarget::Web(target)) => {
                                allowed.contains(target)
                            }
                            _ => *allowed == target,
                        })
                    })
            }
        };
        if is_allowed {
            Ok(())
        } else {
            Err(format!(
                "Events to '{}' are not allowed, see option '-{}'",
                address, ACCESS_EVENTS_ARGUMENT.name
            ))
        }
    }
}

/// Returns the absolute path without "..". Doesn't access the file.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in std::path::absolute(path).ok()?.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    if cfg!(windows) {
        // Upper and lower case are the same.
        return Some(PathBuf::from(normalized.to_string_lossy().to_lowercase()));
    }
    Some(normalized)
}

/// Returns host and port of an address of the SCXML Event I/O Processor.
fn get_program(address: &str) -> Option<String> {
    let mut server = address
        .strip_prefix(TCP_SCHEME)?
        .split('/')
        .next()?
        .to_ascii_lowercase();
    let host_end = server.rfind(']').map_or(0, |index| index + 1);
    if !server[host_end..].contains(':') {
        server.push_str(":80");
    }
    Some(server)
}

fn get_event_target(address: &str) -> Option<EventTarget> {
    // The name isn't converted, as the connection uses it as it is.
    get_program(address).map(EventTarget::Program).or_else(|| {
        let url = Url::parse(address).ok()?;
        WebAddress::of(&url).ok().map(EventTarget::Web)
    })
}

/// Returns true for programs on the same computer. Unusual notations are treated like other
/// computers.
fn is_local_target(address: &str) -> bool {
    if let Some(path) = address.strip_prefix(UNIX_SCHEME) {
        // Network paths of Windows start with two separators.
        let is_separator = |c: char| c == '/' || c == '\\';
        let is_network = path.starts_with(is_separator) && path[1..].starts_with(is_separator);
        return !(cfg!(windows) && (is_network || has_encoded_path(path)));
    }
    if let Some(program) = get_program(address) {
        return program.rsplit_once(':').is_some_and(|(host, _)| {
            matches!(host, "localhost" | "[::1]")
                || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
        });
    }
    let Ok(url) = Url::parse(address) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && match url.host() {
            Some(Host::Domain(name)) => name == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}
