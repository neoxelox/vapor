//! macOS proxy settings, from the System Configuration framework: the
//! proxies of the network the device is on now, as System Settings
//! shows them under Network, Proxies. A proxy auto-configuration script
//! runs in CFNetwork, which runs it in a process of the system.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFIndex, CFType, TCFType};
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::error::{CFError, CFErrorRef};
use core_foundation::number::CFNumber;
use core_foundation::runloop::{CFRunLoop, CFRunLoopRunResult, CFRunLoopSourceInvalidate};
use core_foundation::runloop::{CFRunLoopSource, CFRunLoopSourceRef};
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::url::{CFURL, CFURLCreateWithString, CFURLRef};

use vapor_shared::constants;

use super::{
    HttpsProxy, ProxyScript, ProxySettings, ScriptAnswer, ScriptRoute, ScriptSource, SystemProxy,
};

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCopyProxies(store: *const c_void) -> CFDictionaryRef;
}

/// `CFStreamClientContext`, with the callbacks that may be null as
/// options.
#[repr(C)]
struct ClientContext {
    version: CFIndex,
    info: *mut c_void,
    retain: Option<extern "C" fn(info: *const c_void) -> *const c_void>,
    release: Option<extern "C" fn(info: *const c_void)>,
    copy_description: Option<extern "C" fn(info: *const c_void) -> CFStringRef>,
}

type ResultCallback = extern "C" fn(client: *mut c_void, proxies: CFArrayRef, error: CFErrorRef);

#[link(name = "CFNetwork", kind = "framework")]
unsafe extern "C" {
    fn CFNetworkExecuteProxyAutoConfigurationScript(
        script: CFStringRef,
        target: CFURLRef,
        callback: ResultCallback,
        context: *mut ClientContext,
    ) -> CFRunLoopSourceRef;
    static kCFProxyTypeKey: CFStringRef;
    static kCFProxyHostNameKey: CFStringRef;
    static kCFProxyPortNumberKey: CFStringRef;
    static kCFProxyTypeNone: CFStringRef;
    static kCFProxyTypeHTTP: CFStringRef;
    static kCFProxyTypeHTTPS: CFStringRef;
}

/// The proxies of a network, as the system reports them.
type Proxies = CFDictionary<CFString, CFType>;

/// The run loop mode a script run waits in. A mode of its own, so the
/// wait serves no other source of the thread.
const RUN_LOOP_MODE: &str = "sh.arn.vapor.proxy-script";

/// How long one turn of the run loop waits before it looks again. The
/// answer ends a turn at once.
const RUN_LOOP_WAIT: Duration = Duration::from_secs(60);

/// Where the answer of a script lands: shared by the caller and
/// CFNetwork, which holds one count of it while the run is open.
type Slot = Mutex<Option<ScriptAnswer>>;

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeProxySettings;

impl NativeProxySettings {
    pub fn for_current_host() -> Self {
        Self
    }
}

impl ProxySettings for NativeProxySettings {
    fn https_proxy(&self) -> HttpsProxy {
        // SAFETY: a null store asks for a temporary session, which the
        // function documents. The dictionary that comes back is owned
        // by the caller (the Copy rule), and null means "no answer".
        let raw = unsafe { SCDynamicStoreCopyProxies(std::ptr::null()) };
        if raw.is_null() {
            return HttpsProxy::None;
        }
        // SAFETY: `raw` is a non-null dictionary this call owns.
        let proxies: Proxies = unsafe { CFDictionary::wrap_under_create_rule(raw) };
        let bypass = proxies
            .find(CFString::from_static_string("ExceptionsList"))
            .and_then(|value| value.downcast::<CFArray>())
            .map(|rules| {
                rules
                    .iter()
                    .filter_map(|rule| {
                        // SAFETY: the array holds Core Foundation
                        // objects; each one is retained for the life of
                        // the wrapper, and a value that is no string is
                        // dropped by the downcast.
                        unsafe { CFType::wrap_under_get_rule(*rule) }.downcast::<CFString>()
                    })
                    .map(|rule| rule.to_string())
                    .collect()
            })
            .unwrap_or_default();
        // A script names the proxy of each request, so it comes before
        // a fixed proxy, as in the system's own order.
        if let Some(source) = script_source(&proxies) {
            return HttpsProxy::Script(ProxyScript { source, bypass });
        }
        if number(&proxies, "HTTPSEnable") != Some(1) {
            return HttpsProxy::None;
        }
        let Some(host) = text(&proxies, "HTTPSProxy") else {
            return HttpsProxy::None;
        };
        let Some(port) = number(&proxies, "HTTPSPort")
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0)
        else {
            return HttpsProxy::None;
        };
        HttpsProxy::Fixed(SystemProxy { host, port, bypass })
    }

    fn run_script(&self, script: &str, host: &str) -> Receiver<ScriptAnswer> {
        let (answer, answers) = mpsc::channel();
        let (script, host) = (script.to_string(), host.to_string());
        let late = answer.clone();
        let started = std::thread::Builder::new()
            .name("vapor-proxy-script".to_string())
            .spawn(move || {
                let _ = late.send(run_to_its_end(&script, &host));
            });
        if let Err(error) = started {
            let _ = answer.send(ScriptAnswer::Failed(format!(
                "no thread for the script: {error}"
            )));
        }
        answers
    }
}

fn number(proxies: &Proxies, key: &'static str) -> Option<i64> {
    proxies
        .find(CFString::from_static_string(key))
        .and_then(|value| value.downcast::<CFNumber>())
        .and_then(|number| number.to_i64())
}

fn text(proxies: &Proxies, key: &'static str) -> Option<String> {
    proxies
        .find(CFString::from_static_string(key))
        .and_then(|value| value.downcast::<CFString>())
        .map(|text| text.to_string())
        .filter(|text| !text.trim().is_empty())
}

/// The source of the script that the settings name. With automatic
/// discovery on and no script set, the system itself names an address:
/// the one that DHCP gives, else `http://wpad/wpad.dat`, whether a
/// server is there or not. It reports discovery as on only with such an
/// address: a script that the user set turns discovery off in what the
/// system reports.
fn script_source(proxies: &Proxies) -> Option<ScriptSource> {
    if number(proxies, "ProxyAutoConfigEnable") != Some(1) {
        return None;
    }
    if let Some(script) = text(proxies, "ProxyAutoConfigJavaScript") {
        return Some(ScriptSource::Text(script));
    }
    let address = text(proxies, "ProxyAutoConfigURLString")?;
    let discovered = number(proxies, "ProxyAutoDiscoveryEnable").is_some_and(|on| on != 0);
    Some(if discovered {
        ScriptSource::Discovered(address)
    } else {
        ScriptSource::Url(address)
    })
}

/// Runs `script` for `https://<host>/` on this thread, and waits in a
/// run loop until the system answers, or until the run limit. The source
/// is not invalidated before then: an invalidated run goes on in the
/// system with no one to answer, while the system ends a run that a
/// client still waits for, with a failure, when it takes too long.
fn run_to_its_end(script: &str, host: &str) -> ScriptAnswer {
    let target = CFString::new(&format!("https://{host}/"));
    // SAFETY: the string is a valid CFString for the call; a null
    // allocator and a null base are documented defaults. The URL that
    // comes back is owned by the caller, and null means the text is no
    // URL.
    let raw = unsafe {
        CFURLCreateWithString(
            std::ptr::null(),
            target.as_concrete_TypeRef(),
            std::ptr::null(),
        )
    };
    if raw.is_null() {
        return ScriptAnswer::Failed("the host makes no valid address".to_string());
    }
    // SAFETY: `raw` is a non-null URL this call owns.
    let target = unsafe { CFURL::wrap_under_create_rule(raw) };
    let script = CFString::new(script);
    let slot: Arc<Slot> = Arc::new(Mutex::new(None));
    let mut context = ClientContext {
        version: 0,
        info: Arc::as_ptr(&slot) as *mut c_void,
        retain: Some(retain_slot),
        release: Some(release_slot),
        copy_description: None,
    };
    // SAFETY: the script and the URL are valid for the call. The context
    // names the slot with the callbacks that keep it alive while
    // CFNetwork holds it, and CFNetwork copies the context. The source
    // that comes back is owned by the caller.
    let raw = unsafe {
        CFNetworkExecuteProxyAutoConfigurationScript(
            script.as_concrete_TypeRef(),
            target.as_concrete_TypeRef(),
            answered,
            &mut context,
        )
    };
    if raw.is_null() {
        return ScriptAnswer::Failed("the system did not start the script".to_string());
    }
    // SAFETY: `raw` is a non-null source this call owns.
    let source = unsafe { CFRunLoopSource::wrap_under_create_rule(raw) };
    let mode = CFString::from_static_string(RUN_LOOP_MODE);
    CFRunLoop::get_current().add_source(&source, mode.as_concrete_TypeRef());
    let answer = wait_for_answer(
        &slot,
        Duration::from_secs(constants::provider::HTTP_PROXY_SCRIPT_RUN_LIMIT_SECONDS),
        Instant::now,
        |wait| {
            CFRunLoop::run_in_mode(mode.as_concrete_TypeRef(), wait, true)
                != CFRunLoopRunResult::Finished
        },
    );
    // SAFETY: the source is valid. After an answer the system has taken
    // it off the run loop already; at the limit this ends the run, and
    // no answer is delivered after it.
    unsafe { CFRunLoopSourceInvalidate(source.as_concrete_TypeRef()) };
    answer
}

/// Waits for the answer in `slot`, one turn of the run loop at a time,
/// until `limit` after the start. `turn` runs the run loop for at most
/// the time it gets, and says whether the mode still has a source.
fn wait_for_answer(
    slot: &Slot,
    limit: Duration,
    now: impl Fn() -> Instant,
    mut turn: impl FnMut(Duration) -> bool,
) -> ScriptAnswer {
    let deadline = now() + limit;
    loop {
        if let Some(answer) = taken(slot) {
            return answer;
        }
        let left = deadline.saturating_duration_since(now());
        if left.is_zero() {
            return ScriptAnswer::Failed(format!(
                "the system gave no answer in {} seconds",
                limit.as_secs()
            ));
        }
        if !turn(left.min(RUN_LOOP_WAIT)) {
            // The mode has no source left: the system dropped the run.
            return taken(slot).unwrap_or_else(|| {
                ScriptAnswer::Failed("the system ended the run with no answer".to_string())
            });
        }
    }
}

fn taken(slot: &Slot) -> Option<ScriptAnswer> {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

extern "C" fn retain_slot(info: *const c_void) -> *const c_void {
    // SAFETY: `info` is the pointer of an `Arc<Slot>` that is alive:
    // the caller holds one count, and each retain adds one.
    unsafe { Arc::increment_strong_count(info as *const Slot) };
    info
}

extern "C" fn release_slot(info: *const c_void) {
    // SAFETY: `info` is the pointer of an `Arc<Slot>` with a count that
    // a retain added.
    unsafe { Arc::decrement_strong_count(info as *const Slot) };
}

/// The name that the system gives `error`: its domain and its number.
/// Its description can quote the script, which a server of the network
/// wrote.
fn named(error: &CFError) -> String {
    format!("the error {} of {}", error.code(), error.domain())
}

extern "C" fn answered(client: *mut c_void, proxies: CFArrayRef, error: CFErrorRef) {
    // SAFETY: `client` is the slot the context named, held alive by
    // the count of CFNetwork for the time of the callback.
    let slot = unsafe { &*(client as *const Slot) };
    let answer = if !error.is_null() {
        // SAFETY: a non-null error that the callback lends.
        let error = unsafe { CFError::wrap_under_get_rule(error) };
        ScriptAnswer::Failed(named(&error))
    } else if proxies.is_null() {
        ScriptAnswer::Failed("the script gave no list".to_string())
    } else {
        // SAFETY: a non-null array that the callback lends; the wrapper
        // retains it.
        let proxies: CFArray<CFType> = unsafe { CFArray::wrap_under_get_rule(proxies) };
        ScriptAnswer::Routes(
            proxies
                .iter()
                .filter_map(|entry| route_of(&entry))
                .collect(),
        )
    };
    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(answer);
}

/// One entry of the list a script gave: a dictionary with a kind, and
/// a host and a port for a proxy.
fn route_of(entry: &CFType) -> Option<ScriptRoute> {
    let entry = entry.downcast::<CFDictionary>()?;
    // SAFETY: the entry is a dictionary of the list, retained by its
    // wrapper, whose keys and values are Core Foundation objects.
    let entry: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_get_rule(entry.as_concrete_TypeRef()) };
    // SAFETY: reads of constant strings of CFNetwork, which are set
    // when the framework loads and never change.
    let constants = unsafe {
        [
            kCFProxyTypeKey,
            kCFProxyHostNameKey,
            kCFProxyPortNumberKey,
            kCFProxyTypeNone,
            kCFProxyTypeHTTP,
            kCFProxyTypeHTTPS,
        ]
    };
    let [type_key, host_key, port_key, direct, http, https] = constants.map(|constant| {
        // SAFETY: a constant string of CFNetwork, which the wrapper
        // retains.
        unsafe { CFString::wrap_under_get_rule(constant) }
    });
    let kind = entry.find(&type_key)?.downcast::<CFString>()?;
    if kind == direct {
        return Some(ScriptRoute::Direct);
    }
    if kind == http || kind == https {
        let host = entry.find(&host_key)?.downcast::<CFString>()?.to_string();
        let port = entry
            .find(&port_key)?
            .downcast::<CFNumber>()?
            .to_i64()
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0)?;
        return Some(ScriptRoute::Proxy { host, port });
    }
    Some(ScriptRoute::Other(kind.to_string()))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn proxies(numbers: &[(&'static str, i64)], texts: &[(&'static str, &str)]) -> Proxies {
        let numbers = numbers
            .iter()
            .map(|(key, value)| (*key, CFNumber::from(*value).as_CFType()));
        let texts = texts
            .iter()
            .map(|(key, value)| (*key, CFString::new(value).as_CFType()));
        let pairs: Vec<(CFString, CFType)> = numbers
            .chain(texts)
            .map(|(key, value)| (CFString::from_static_string(key), value))
            .collect();
        CFDictionary::from_CFType_pairs(&pairs)
    }

    #[test]
    fn an_address_is_a_discovered_one_only_while_the_system_reports_discovery() {
        const DISCOVERED: &str = "http://wpad/wpad.dat";
        const SET: &str = "http://proxy.example/proxy.pac";
        let script = ("ProxyAutoConfigEnable", 1);
        assert_eq!(
            script_source(&proxies(
                &[script, ("ProxyAutoDiscoveryEnable", 1)],
                &[("ProxyAutoConfigURLString", DISCOVERED)],
            )),
            Some(ScriptSource::Discovered(DISCOVERED.to_string()))
        );
        // A script that the user set, with discovery on next to it and
        // with discovery never touched.
        for discovery in [&[script, ("ProxyAutoDiscoveryEnable", 0)][..], &[script]] {
            assert_eq!(
                script_source(&proxies(discovery, &[("ProxyAutoConfigURLString", SET)])),
                Some(ScriptSource::Url(SET.to_string()))
            );
        }
        assert_eq!(
            script_source(&proxies(
                &[
                    ("ProxyAutoConfigEnable", 0),
                    ("ProxyAutoDiscoveryEnable", 1)
                ],
                &[("ProxyAutoConfigURLString", SET)],
            )),
            None
        );
    }

    /// A run loop that never answers, on a clock that moves by the time
    /// of each turn: the wait ends at the limit, with a failure.
    #[test]
    fn a_run_with_no_answer_ends_at_the_limit() {
        let start = Instant::now();
        let clock = Cell::new(start);
        let slot: Slot = Mutex::new(None);
        let mut turns = 0;
        let answer = wait_for_answer(
            &slot,
            Duration::from_secs(constants::provider::HTTP_PROXY_SCRIPT_RUN_LIMIT_SECONDS),
            || clock.get(),
            |wait| {
                turns += 1;
                clock.set(clock.get() + wait);
                true
            },
        );
        assert!(matches!(answer, ScriptAnswer::Failed(_)), "{answer:?}");
        assert_eq!(
            clock.get() - start,
            Duration::from_secs(constants::provider::HTTP_PROXY_SCRIPT_RUN_LIMIT_SECONDS)
        );
        assert_eq!(turns, 10, "turns of one minute");
    }

    #[test]
    fn an_answer_in_a_turn_ends_the_wait() {
        let slot: Slot = Mutex::new(None);
        let mut turns = 0;
        let answer = wait_for_answer(&slot, Duration::from_secs(60), Instant::now, |_| {
            turns += 1;
            if turns == 2 {
                *slot.lock().expect("slot") = Some(ScriptAnswer::Routes(vec![ScriptRoute::Direct]));
            }
            true
        });
        assert_eq!(answer, ScriptAnswer::Routes(vec![ScriptRoute::Direct]));
        assert_eq!(turns, 2);
    }

    #[test]
    fn a_run_that_the_system_drops_ends_with_a_failure() {
        let slot: Slot = Mutex::new(None);
        let answer = wait_for_answer(&slot, Duration::from_secs(60), Instant::now, |_| false);
        assert!(matches!(answer, ScriptAnswer::Failed(_)), "{answer:?}");
    }

    /// The description of an error of the system can quote the script.
    #[test]
    fn a_failure_of_the_system_is_named_by_its_domain_and_number() {
        use core_foundation::error::{CFErrorCreate, kCFErrorLocalizedDescriptionKey};
        // SAFETY: the key is a constant string of the system.
        let key = unsafe { CFString::wrap_under_get_rule(kCFErrorLocalizedDescriptionKey) };
        let quoted = CFString::new("the text of the script");
        let details = CFDictionary::from_CFType_pairs(&[(key, quoted)]);
        let domain = CFString::new("kCFErrorDomainCFNetwork");
        // SAFETY: the domain and the details live for the call, which
        // retains them, and the caller owns the error that comes back.
        let error = unsafe {
            CFError::wrap_under_create_rule(CFErrorCreate(
                std::ptr::null(),
                domain.as_concrete_TypeRef(),
                308,
                details.as_concrete_TypeRef(),
            ))
        };
        assert_eq!(error.description().to_string(), "the text of the script");
        assert_eq!(named(&error), "the error 308 of kCFErrorDomainCFNetwork");
    }
}
