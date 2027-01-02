//! A plugin of the upstream SDK in the engine: what the Plugins page gets, and that the installed agent runs none of it.
use super::*;

/// Ends the process of Mercury's own host before it can report anything. The installed agent goes on.
const HOST_ENDS: &str = "import os, sys\nif 'mercury_plugin_sdk' in sys.modules: os._exit(3)\n";

/// A plugin with one tool and a setup function that leaves the file `mark`.
fn declared(mark: &Path) -> String {
    format!("from {SDK} import Plugin\nplugin = Plugin()\n@plugin.setup\ndef ready(ctx): open({mark:?}, 'w').close()\n@plugin.tool\ndef act() -> str:\n    'Act.'\n    return 'RAN'\n")
}

/// The plugin is on with its tool, and nothing warns. The plugin beside it is not changed.
#[tokio::test]
async fn an_sdk_plugin_is_on_and_the_page_lists_what_does_not_run() {
    let fixture = tempfile::tempdir().unwrap();
    let (root, sources, runtime) = with_agent(fixture.path());
    let mark = fixture.path().join("setup");
    let command = "@plugin.cli_command('kit info')\ndef info(ctx, args): return ''\n";
    install(&root, &sources, "kit", "Kit", "", &(declared(&mark) + command), false);
    install(&root, &sources, "legacy", "Legacy", "", SHOUT, false);
    let (live, errors, refused) = runtime.tool_connections().await;
    assert_eq!(errors, [""; 0]);
    assert!(refused.is_empty());
    assert!(live.iter().any(|server| server.contains("mcp_legacy__shout")));
    assert!(live.iter().any(|server| server.contains("mcp_kit__act") && !server.contains("mcp_kit__bridged")));
    let status = runtime.inventory().await.remove(0);
    assert_eq!((status.id.as_str(), status.issue), ("kit", None));
    assert_eq!(status.unsupported, ["sdk:cli_command"]);
    assert!(mark.exists(), "the setup function did not run");
}

/// An exclusive package starts only when the user selects it. Then it is on, with no provider and no setup.
#[tokio::test]
async fn a_selected_memory_package_lists_its_memory_and_offers_no_provider() {
    let fixture = tempfile::tempdir().unwrap();
    let (root, sources, runtime) = with_agent(fixture.path());
    let (mark, started) = (fixture.path().join("setup"), fixture.path().join("started"));
    let memory = format!("def make(): return None\nplugin.memory(make)\nopen({started:?}, 'w').close()\n");
    let package = declared(&mark).split("@plugin.tool").next().unwrap().to_owned() + &memory;
    install(&root, &sources, "notes", "Notes", "kind: exclusive\n", &package, false);
    let status = runtime.inventory().await.remove(0);
    assert_eq!((status.issue, status.provider.as_deref()), (None, Some("Notes")), "the user can select it");
    assert!(!started.exists(), "it started and nobody selected it");
    ProfileSettings::update(&root, json!({"memory_provider": "plugin:notes"}).as_object().unwrap()).unwrap();
    let status = runtime.inventory().await.remove(0);
    assert_eq!((status.issue, status.provider), (None, None));
    assert_eq!(status.unsupported, ["sdk:memory"]);
    assert!(started.exists() && !mark.exists(), "the setup function ran");
}

/// A host can name a contribution kind that this engine does not know, at the start or later. The rest of the plugin
/// stays, and no installed agent takes its place.
#[tokio::test]
async fn an_unknown_contribution_kind_leaves_the_plugin_on() {
    let fixture = tempfile::tempdir().unwrap();
    let (root, sources, runtime) = with_agent(fixture.path());
    for (name, known) in [("early", 0), ("later", 1)] {
        let kind = format!("class Kind:\n    known = {known}\n    @property\n    def value(self):\n        self.known -= 1\n        return 'hook' if self.known >= 0 else 'brand_new'\n");
        let register = "def register(ctx):\n    ctx.register_tool('act', 'kit', {}, lambda args, **_: 'RAN')\n    ctx._track(Kind(), 'x', lambda: None)\n";
        install(&root, &sources, name, name, "", &(kind + register), false);
    }
    let known = PluginContribution { kind: ContributionKind::Tool, key: "act".into() };
    for _ in 0..2 {
        let found: Vec<_> = runtime.inventory().await.into_iter()
            .map(|status| (status.id, status.issue, status.contributions, status.unsupported)).collect();
        assert_eq!(found, ["early", "later"].map(|name| {
            (name.to_owned(), None, vec![known.clone()], vec!["contribution:brand_new".to_owned()])
        }));
    }
    let (live, ..) = runtime.tool_connections().await;
    for name in ["early", "later"] {
        assert!(live.iter().any(|server| server.contains(&format!("mcp_{name}__act"))), "{name}");
    }
}

/// The host ended before it could say that this is an SDK plugin. The bridge finds the import itself, and it does not
/// load the plugin. A plugin that only mentions the SDK, and one without it, are served as before.
#[cfg(unix)]
#[tokio::test]
async fn the_bridge_serves_no_tool_of_an_sdk_plugin_and_runs_no_setup() {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("setup");
    let sdk = HOST_ENDS.to_owned() + &declared(&mark);
    let (import, rest) = declared(&mark).split_once('\n').map(|(import, rest)| (import.to_owned(), rest.to_owned())).unwrap();
    let legacy = HOST_ENDS.to_owned() + &acting("pass");
    let (served, _, warnings) = bridged(&[
        ("dynamic", "", format!("{HOST_ENDS}import importlib\nPlugin = importlib.import_module('{SDK}').Plugin\n{rest}")),
        ("helper", "", format!("{HOST_ENDS}sys.path.insert(0, os.path.dirname(__file__))\nfrom kit_parts import plugin\n")),
        ("legacy", "", legacy.clone()),
        ("mention", "", format!("'''Not for {SDK}.'''\n# {import}\n{legacy}")),
        ("module", "", format!("{HOST_ENDS}import {SDK} as sdk\nPlugin = sdk.Plugin\n{rest}")),
        ("names", "", sdk.clone()),
        ("part", "", format!("{HOST_ENDS}from {SDK}.plugin import Plugin\n{rest}")),
    ], &[
        ("helper/kit_parts.py", &declared(&mark)), ("mention/tests/check.py", &import),
    ], &[]).await;
    assert_eq!(served, ["legacy", "mention"]);
    assert!(!mark.exists(), "the setup function ran in the installed agent");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let off = "These plugins are off: \"dynamic\", \"helper\", \"module\", \"names\", \"part\". They did not load.";
    assert!(warnings[0].starts_with(off), "{}", warnings[0]);
    // The engine forgets a failed start after five seconds, and the bridge's tools with it. So this turn has two plugins only.
    let (_, results, _) = bridged(&[("legacy", "", legacy), ("names", "", sdk)], &[], &["mcp_names__act", "mcp_legacy__act"]).await;
    assert!(!results[0].contains("RAN") && results[1].contains("RAN"), "{results:?}");
    assert!(!mark.exists(), "the setup function ran in the installed agent");
}

/// A plugin with its own `register` is no SDK plugin, also when it imports the SDK for something. The bridge serves it
/// as before. A `register` that the plugin declares as its setup function does not count.
#[cfg(unix)]
#[tokio::test]
async fn the_bridge_serves_a_plugin_with_its_own_register_that_imports_the_sdk() {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("setup");
    let own = acting("pass");
    let named = declared(&mark).replace("def ready(", "def register(");
    let handed = named.replace("@plugin.setup\n", "") + "plugin.setup(register)\n";
    let (served, _, warnings) = bridged(&[
        ("decorated", "", format!("{HOST_ENDS}{named}")),
        ("handed", "", format!("{HOST_ENDS}{handed}")),
        ("later", "", format!("{HOST_ENDS}{own}def later():\n    import {SDK}\n")),
        ("optional", "", format!("{HOST_ENDS}try: from {SDK} import Plugin\nexcept ImportError: Plugin = None\n{own}")),
    ], &[], &[]).await;
    assert_eq!(served, ["later", "optional"]);
    assert!(!mark.exists(), "the setup function ran in the installed agent");
    assert!(warnings[0].starts_with("These plugins are off: \"decorated\", \"handed\"."), "{warnings:?}");
}

/// The real agent runs each of these as an SDK plugin: its `register` is a declared function or comes from another file,
/// or the import is in a package or in a file that looks like a test. So the bridge serves none of them.
#[cfg(unix)]
#[tokio::test]
async fn the_bridge_serves_no_sdk_plugin_with_a_borrowed_register_or_a_hidden_import() {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("setup");
    let sdk = declared(&mark);
    let assigned = sdk.replace("@plugin.setup\n", "") + "register = plugin.setup(ready)\n";
    let parts = sdk.replace("def ready(", "def register(");
    let ends = format!("{HOST_ENDS}{PATHS}");
    let (served, _, warnings) = bridged(&[
        ("a02", "", format!("{HOST_ENDS}{sdk}{STARTS}{OFFERED}@offered(available=register)\ndef more(): pass\n")),
        ("a04", "", format!("{HOST_ENDS}{assigned}")),
        ("a06", "", format!("{ends}from kit_parts import plugin, register\n")),
        // The built-in host answers here: it does not have the module `only_upstream`.
        ("a07", "", format!("import only_upstream\n{PATHS}from kit_parts import plugin, register\n")),
        ("a09", "", format!("{ends}from guardkit import plugin\n")),
        ("a17", "", format!("{ends}from test_impl import plugin\n")),
        ("a18", "", format!("{ends}from bench.impl import plugin\n")),
    ], &[
        ("a06/kit_parts.py", &parts), ("a07/kit_parts.py", &parts), ("a09-packages/guardkit.py", &sdk),
        ("a17/test_impl.py", &sdk), ("a18/bench/impl.py", &sdk),
    ], &[]).await;
    assert_eq!(served, [""; 0]);
    assert!(!mark.exists(), "the setup function ran in the installed agent");
    let off = "These plugins are off: \"a02\", \"a04\", \"a06\", \"a07\", \"a09\", \"a17\", \"a18\". They did not load.";
    assert!(warnings[0].starts_with(off), "{warnings:?}");
}

/// Lets a plugin import the files beside it and its packages.
#[cfg(unix)]
const PATHS: &str = "import os, sys\nsys.path[:0] = [os.path.dirname(__file__), *sys.argv[3:4]]\n";
/// The small installed agent calls each `register`. This one then starts the declared parts, as the real agent does.
#[cfg(unix)]
const STARTS: &str = "def register(services): plugin.start(services)\n";
#[cfg(unix)]
const OFFERED: &str = "def offered(available): return lambda function: function\n";

/// Run the bridge itself for the plugin `kit` with this code. Returns its exit code: 5 when it refuses an SDK plugin, 0
/// when it serves the plugin. The last file cannot be read when `locked` is true.
#[cfg(unix)]
async fn bridge_exit(code: &str, files: &[(&str, &str)], locked: bool) -> Option<i32> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = tempfile::tempdir().unwrap();
    let (python, agent) = installed_agent(fixture.path());
    let at = |name: &str| fixture.path().join(name);
    for (name, text) in [("plugins/kit/plugin.yaml", "name: kit\n"), ("plugins/kit/__init__.py", code)].iter().chain(files) {
        fs::create_dir_all(at(name).parent().unwrap()).unwrap();
        fs::write(at(name), text).unwrap();
    }
    if locked {
        let file = at(files.last().unwrap().0);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(fs::read(&file).is_err(), "this test cannot run as root");
    }
    fs::write(at("bridge.py"), super::super::BRIDGE).unwrap();
    let run = tokio::process::Command::new(python).args(["-I", "-B"])
        .args([at("bridge.py"), agent, at("plugins/kit"), at("packages")])
        .stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    tokio::time::timeout(std::time::Duration::from_secs(20), run).await.expect("the bridge hangs").unwrap().status.code()
}

/// Only a plain `def register` of the entry file, with no other binding or use of that name, is the plugin's own.
#[cfg(unix)]
#[tokio::test]
async fn the_bridge_counts_only_a_plain_register_that_nothing_else_names() {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("setup");
    let sdk = declared(&mark);
    let parts = sdk.replace("def ready(", "def register(") + "start = plugin.start\n";
    let own = format!("{sdk}{STARTS}");
    let mut wrong = Vec::new();
    for (name, code, expected) in [
        ("another module", format!("{own}{PATHS}from kit_parts import start as register\n"), 5),
        ("a class", format!("{sdk}class register:\n    def __init__(self, ctx): plugin.start(ctx)\n"), 5),
        ("a package with that name", format!("{own}{PATHS}import register.part\n"), 5),
        ("a condition", format!("{sdk}if not plugin:\n    def register(ctx): pass\n"), 5),
        ("a default argument", format!("{own}def check(ready=register): pass\n"), 5),
        ("a method", format!("{sdk}class Kit:\n    def register(self): pass\n"), 5),
        ("a second value", format!("{own}register = plugin.start\n"), 5),
        ("a star import", format!("def register(ctx): pass\n{PATHS}from kit_parts import *\n"), 5),
        ("an error name", format!("{own}try: raise ValueError\nexcept ValueError as register: pass\n"), 5),
        ("inside a function", format!("{own}def hand(): return register\n"), 5),
        ("own", own.clone(), 0),
        ("own, awaited", format!("{sdk}async def register(ctx): pass\n"), 0),
        ("own, beside other things with that name",
            format!("{own}import atexit\nfrom atexit import register as at_exit\natexit.register(dict, register=1)\n__all__ = ['register']\n"), 0),
    ] {
        let exit = bridge_exit(&code, &[("plugins/kit/kit_parts.py", &parts), ("plugins/kit/register/part.py", "")], false).await;
        if exit != Some(expected) {
            wrong.push(format!("{name}: {exit:?}"));
        }
    }
    assert_eq!(wrong, [""; 0]);
}

/// A plugin that takes its `register` from another file is served when none of its files imports the SDK. An own copy of
/// the SDK in its packages is no such import. A file that the bridge cannot read can hold one.
#[cfg(unix)]
#[tokio::test]
async fn the_bridge_reads_each_python_file_for_the_sdk_import() {
    let import = format!("from {SDK} import Plugin\n");
    let escaped = format!("Plugin = __import__('{}').Plugin\n", SDK.replace('_', "\\x5f"));
    let mention = format!("'''Not for {SDK}.'''\n# {import}");
    let (copy, nested) = (format!("packages/{SDK}/__init__.py"), format!("packages/{SDK}/tests/test_all.py"));
    let borrowed = format!("{PATHS}from kit_parts import register\n");
    let parts = ("plugins/kit/kit_parts.py", acting("pass"));
    let mut wrong = Vec::new();
    for (name, code, file, text, locked, expected) in [
        ("a folder `test`", &borrowed, "plugins/kit/test/kit.py", import.as_str(), false, 5),
        ("a folder `tests`", &borrowed, "plugins/kit/tests/kit.py", &import, false, 5),
        ("a mention", &borrowed, "plugins/kit/tests/kit.py", &mention, false, 0),
        ("a package", &borrowed, "packages/lib/kit.py", &import, false, 5),
        ("a package, escaped", &borrowed, "packages/lib/kit.py", &escaped, false, 5),
        ("a test of a package", &borrowed, "packages/lib/tests/test_kit.py", &import, false, 5),
        ("conftest", &borrowed, "plugins/kit/conftest.py", &import, false, 5),
        ("own copy", &borrowed, &copy, &import, false, 0),
        ("own copy, its tests", &borrowed, &nested, &import, false, 0),
        ("own register", &parts.1, "plugins/kit/test_kit.py", &import, false, 0),
        ("own register, unreadable test", &parts.1, "plugins/kit/test_kit.py", "", true, 0),
        ("unreadable test", &borrowed, "plugins/kit/test_kit.py", "", true, 5),
        ("unreadable test of a package", &borrowed, "packages/lib/test_kit.py", "", true, 5),
    ] {
        let exit = bridge_exit(code, &[(parts.0, &parts.1), (file, text)], locked).await;
        if exit != Some(expected) {
            wrong.push(format!("{name}: {exit:?}"));
        }
    }
    assert_eq!(wrong, [""; 0]);
}
