//! CocoaPods, user-local and pinned: Homebrew's portable Ruby (relocatable, any glibc Linux) and the gems of
//! tools/dev/cocoapods/gems.lock at their exact versions, in $XDG_DATA_HOME/omarchy-apple-dev/cocoapods (POD_HOME). The
//! `pod` tool runs it with what Podfiles and podspec hooks expect of a Mac answered on Linux (linux.rb and
//! node-linux.js preloaded, the shims first on PATH); ~/.local/bin/pod links to its wrapper.
use super::super::status::Piece;
use super::super::{assets, command, data_dir, home, pins, sh, stream, tempdir, tools};
use super::download;
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const GEMS: &str = include_str!("../../../../../dev/cocoapods/gems.lock");

pub fn pod_home() -> PathBuf {
    data_dir("cocoapods")
}

/// Where the `pod` wrapper is (~/.local/bin/pod links to it)
pub fn bin_dir() -> PathBuf {
    pod_home().join("bin")
}

/// The `pod` wrapper, when installed
pub fn pod() -> Option<PathBuf> {
    let p = bin_dir().join("pod");
    p.is_file().then_some(p)
}

/// (name, version) per gem
fn gems() -> impl Iterator<Item = (&'static str, &'static str)> {
    GEMS.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' '))
}

fn pinned() -> &'static str {
    gems().find(|(n, _)| *n == "cocoapods").map(|(_, v)| v).unwrap_or("")
}

/// What the install writes to POD_HOME/stamp: the Ruby version and a hash of the gem list
fn stamp() -> String {
    use sha2::Digest;
    let list: String = GEMS.lines().filter(|l| !l.starts_with('#')).map(|l| format!("{l}\n")).collect();
    let h = sha2::Sha256::digest(list.as_bytes());
    format!("ruby {}, {}", pins::get("ruby").version, &format!("{h:x}")[..16])
}

fn installed() -> bool {
    let h = pod_home();
    // the wrapper too: an older install's ran the gems with files from omarchy-apple-dev's checkout
    h.join("ruby/bin/ruby").is_file()
        && std::fs::read_to_string(h.join("stamp")).is_ok_and(|s| s.trim() == stamp())
        && std::fs::read_to_string(bin_dir().join("pod")).is_ok_and(|s| s.contains(" tool pod "))
}

pub fn piece() -> Piece {
    let (state, detail) = match (pod(), installed()) {
        (Some(_), true) => ("ok", format!("CocoaPods {} in {}", pinned(), pod_home().display())),
        (Some(_), false) => ("stale", format!("installed, but not the pinned set (CocoaPods {})", pinned())),
        // optional: only React Native, Expo and Flutter apps with CocoaPods plugins need it
        (None, _) => ("warn", "not installed (React Native, Expo and Flutter plugins with a Podfile need it; about 70 MB, no root)".to_string()),
    };
    Piece::new("cocoapods", "CocoaPods", state, detail, if state == "ok" { "" } else { "x86sim dev setup cocoapods" })
}

/// `x86sim dev setup cocoapods`: Ruby, the gems, the wrapper
pub fn install(say: &mut dyn FnMut(&str)) -> Result<i32> {
    say("== cocoapods: install");
    let h = pod_home();
    let ruby = h.join("ruby/bin/ruby");
    let rv = pins::get("ruby");
    if installed() {
        say(&format!("CocoaPods {} (Ruby {}) already installed in {}", pinned(), rv.version, h.display()));
    } else {
        std::fs::create_dir_all(&h)?;
        let have = crate::dev::stdout(Command::new(&ruby).args(["-e", "print RUBY_VERSION"])).unwrap_or_default();
        if have != rv.version {
            say(&format!("== Ruby {} (Homebrew portable Ruby)", rv.version));
            let tmp = tempdir(&h, ".dl")?;
            download(rv, &tmp.0.join("ruby.tar.gz"), say)?;
            sh(Command::new("tar").arg("xzf").arg(tmp.0.join("ruby.tar.gz")).arg("-C").arg(&tmp.0))?;
            for d in ["ruby", "gems"] {
                let _ = std::fs::remove_dir_all(h.join(d));
            }
            std::fs::rename(tmp.0.join("portable-ruby").join(&rv.version), h.join("ruby"))?;
        }
        say(&format!("== CocoaPods {} and its gems (gems.lock)", pinned()));
        let gem = |args: &[&str]| {
            let mut c = Command::new(h.join("ruby/bin/gem"));
            c.args(args).env("GEM_HOME", h.join("gems")).env("GEM_PATH", h.join("gems")).env_remove("RUBYOPT").env_remove("RUBYLIB").stdin(Stdio::null());
            c
        };
        // bigdecimal and nkf build a native extension: cc and make (base-devel / build-essential)
        for (name, ver) in gems() {
            if !gem(&["list", "-i", &format!("^{name}$"), "-v", ver]).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
                anyhow::ensure!(stream(gem(&["install", "--no-document", "--ignore-dependencies", "-v", ver, name]), &mut |_| {})? == 0, "gem install {name} {ver} failed");
                say(&format!("   {name} {ver}"));
            }
        }
        std::fs::write(h.join("stamp"), format!("{}\n", stamp()))?;
    }
    tools::write_wrapper(&bin_dir(), "pod")?;
    // on PATH: ours, or none at all (a `pod` there that is not this install's is left alone)
    let link = home().join(".local/bin/pod");
    let ours = std::fs::read_link(&link).is_ok_and(|t| t == bin_dir().join("pod"))
        || std::fs::read_to_string(&link).is_ok_and(|s| s.contains("tool pod") || s.contains("omarchy-apple-dev cocoapods wrapper"));
    if !link.exists() || ours {
        std::fs::create_dir_all(link.parent().unwrap())?;
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(bin_dir().join("pod"), &link)?;
        say(&format!("pod: {} -> {}", link.display(), bin_dir().join("pod").display()));
    } else {
        say(&format!("pod: {} is not this install's; use {}", link.display(), bin_dir().join("pod").display()));
    }
    let mut c = command(bin_dir().join("pod"));
    c.arg("--version");
    stream(c, say)
}

/// `x86sim tool pod ARGS`: CocoaPods in its own Ruby
pub fn run(args: Vec<OsString>) -> Result<i32> {
    let h = pod_home();
    let d = assets().join("cocoapods");
    let node = match std::env::var("NODE_OPTIONS") {
        Ok(o) if !o.is_empty() => format!("--require \"{}\" {o}", d.join("node-linux.js").display()),
        _ => format!("--require \"{}\"", d.join("node-linux.js").display()),
    };
    // the Swift toolchain's clang (the shims call it) and the shims first
    let tc = super::sdk::toolchain_root().map(|r| r.join("usr/bin")).unwrap_or_else(|_| "/usr/bin".into());
    let mut path = super::super::shims::path_dirs();
    path.extend([h.join("gems/bin"), h.join("ruby/bin"), tc]);
    path.extend(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default());
    let mut c = Command::new(h.join("ruby/bin/ruby"));
    c.arg(h.join("gems/bin/pod")).args(args);
    c.env("GEM_HOME", h.join("gems")).env("GEM_PATH", h.join("gems")).env_remove("RUBYLIB").env_remove("BUNDLE_GEMFILE");
    c.env("RUBYOPT", format!("-r{}", d.join("linux.rb").display())).env("NODE_OPTIONS", node).env("PATH", std::env::join_paths(path)?);
    // CocoaPods refuses to run without a UTF-8 locale
    let loc = format!("{}{}", std::env::var("LANG").unwrap_or_default(), std::env::var("LC_ALL").unwrap_or_default());
    if !loc.contains("UTF-8") && !loc.contains("utf8") {
        c.env("LANG", "C.UTF-8");
    }
    Err(anyhow::Error::from(c.exec()).context(format!("running {}", h.join("ruby/bin/ruby").display())))
}

/// `pod ARGS` in DIR (the ios/ folder of a React Native app, or wherever the Podfile is)
pub fn pod_command(dir: &Path, args: &[String]) -> Result<Command> {
    let p = pod().context("CocoaPods is not installed: x86sim dev setup cocoapods")?;
    let mut c = command(p);
    c.args(args).current_dir(dir);
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_matches_the_installers() {
        // install.sh: "ruby $RUBY_VERSION, $(grep -v '^#' gems.lock | sha256sum | cut -c1-16)"
        assert_eq!(stamp(), "ruby 3.4.6, 4e912e2d12c76e5b");
        assert_eq!(pinned(), "1.16.2");
        assert_eq!(gems().count(), 41);
    }

    /// CocoaPods' scripts start #!/bin/sh and are bash (`set -o pipefail`, `function`), and their [CP] phases run them
    /// by their path: where /bin/sh is dash (Debian, Ubuntu) a React Native app's "[CP] Copy XCFrameworks" failed with
    /// "set: Illegal option -o pipefail". After `pod install`, linux.rb has them start #!/bin/bash there. Needs a ruby
    #[test]
    fn pod_scripts_run_where_sh_is_not_bash() {
        let Some(ruby) = Some(pod_home().join("ruby/bin/ruby")).filter(|r| r.is_file()).or_else(|| crate::dev::which("ruby")) else {
            return eprintln!("skipped: no ruby");
        };
        let d = crate::aot::scratch().join(format!("pod-scripts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let script = d.join("Pods/Target Support Files/Dep/Dep-xcframeworks.sh");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "#!/bin/sh\nset -e\nset -u\nset -o pipefail\n\nfunction say {\n  echo \"$1\" | cat\n}\nsay ok\n/usr/bin/codesign --help >/dev/null 2>&1 || true\n").unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let run = || Command::new(&script).output().unwrap();
        let sh_is_bash = std::fs::canonicalize("/bin/sh").is_ok_and(|p| p.file_name().is_some_and(|n| n == "bash"));
        if !sh_is_bash {
            // as CocoaPods writes it: Ubuntu 24.04's dash stops at "set: Illegal option -o pipefail", a dash that has
            // pipefail (Ubuntu 26.04's) at "function: not found"
            assert!(!run().status.success());
        }
        let fix = |sh: &str| {
            let st = Command::new(&ruby).arg(format!("-r{}", assets().join("cocoapods/linux.rb").display())).args(["-e", "OADCocoaPodsLinux.fix_scripts(ARGV[0], ARGV[1] == 'bash')"]).arg(&d).arg(sh).status().unwrap();
            assert!(st.success());
            std::fs::read_to_string(&script).unwrap()
        };
        // /bin/sh is bash (macOS, Arch, Fedora): the shebang stays; codesign is called by name
        let t = fix("bash");
        assert!(t.starts_with("#!/bin/sh\n") && t.contains("\ncodesign --help") && !t.contains("/usr/bin/codesign"), "{t}");
        // another /bin/sh: bash, once
        let t = fix("dash");
        assert!(t.starts_with("#!/bin/bash\nset -e\n"), "{t}");
        assert_eq!(fix("dash"), t);
        let o = run();
        assert!(o.status.success() && String::from_utf8_lossy(&o.stdout) == "ok\n", "{o:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// React Native's codegen phase copies with `/bin/cp -R -X` (BSD cp's "no extended attributes"), which GNU cp
    /// refuses. After `pod install`, linux.rb drops the -X from the react-native package the Podfile loaded. Needs a ruby
    #[test]
    fn react_native_codegen_copies_with_gnu_cp() {
        let Some(ruby) = Some(pod_home().join("ruby/bin/ruby")).filter(|r| r.is_file()).or_else(|| crate::dev::which("ruby")) else {
            return eprintln!("skipped: no ruby");
        };
        let d = crate::aot::scratch().join(format!("rn-codegen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let rn = d.join("node_modules/react-native/scripts");
        let script = rn.join("react_native_pods_utils/script_phases.sh");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(rn.join("react_native_pods.rb"), "").unwrap();
        // as React Native 0.81's moveOutputs
        std::fs::write(&script, "#!/bin/bash\nmkdir -p \"$2\"\n/bin/cp -R -X \"$1/.\" \"$2\" || exit 1\n").unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("out/spec.h"), "x").unwrap();
        let run = || Command::new("bash").arg(&script).arg(d.join("out")).arg(d.join("copy")).output().unwrap();
        assert!(!run().status.success());
        let fix = || {
            let st = Command::new(&ruby)
                .arg(format!("-r{}", assets().join("cocoapods/linux.rb").display()))
                .args(["-e", "require ARGV[0]; OADCocoaPodsLinux.fix_react_native"])
                .arg(rn.join("react_native_pods.rb"))
                .status()
                .unwrap();
            assert!(st.success());
            std::fs::read_to_string(&script).unwrap()
        };
        let t = fix();
        assert!(t.contains("\n/bin/cp -R \"$1/.\" \"$2\" || exit 1\n"), "{t}");
        assert_eq!(fix(), t);
        let o = run();
        assert!(o.status.success() && d.join("copy/spec.h").is_file(), "{o:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// react-native-screens 4.16 to 4.23 has `static constexpr auto X = @17;`, which only Apple's clang takes (constant
    /// number literals). After `pod install`, linux.rb makes them `static NSNumber *const` in development pods under
    /// node_modules, and leaves a project's own local pods alone. Needs a ruby
    #[test]
    fn constexpr_literals_in_node_modules_pods() {
        let Some(ruby) = Some(pod_home().join("ruby/bin/ruby")).filter(|r| r.is_file()).or_else(|| crate::dev::which("ruby")) else {
            return eprintln!("skipped: no ruby");
        };
        let d = crate::aot::scratch().join(format!("constexpr-literals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let src = "static constexpr auto DEFAULT_TITLE_FONT_SIZE = @17;\nstatic constexpr auto LARGE = @34;\nstatic constexpr int N = 3;\n";
        let (rns, own) = (d.join("node_modules/react-native-screens/ios/RNSScreenStackHeaderConfig.mm"), d.join("mine/Mine.mm"));
        for f in [&rns, &own] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, src).unwrap();
        }
        std::fs::create_dir_all(d.join("ios")).unwrap();
        std::fs::write(d.join("ios/Podfile.lock"), "EXTERNAL SOURCES:\n  RNScreens:\n    :path: \"../node_modules/react-native-screens\"\n  Mine:\n    :path: \"../mine\"\n").unwrap();
        let fix = || {
            let st = Command::new(&ruby)
                .arg(format!("-r{}", assets().join("cocoapods/linux.rb").display()))
                .args(["-e", "OADCocoaPodsLinux.fix_constexpr_literals(ARGV[0])"])
                .arg(d.join("ios"))
                .status()
                .unwrap();
            assert!(st.success());
            std::fs::read_to_string(&rns).unwrap()
        };
        let t = fix();
        assert_eq!(t, "static NSNumber *const DEFAULT_TITLE_FONT_SIZE = @17;\nstatic NSNumber *const LARGE = @34;\nstatic constexpr int N = 3;\n");
        assert_eq!(fix(), t);
        assert_eq!(std::fs::read_to_string(&own).unwrap(), src);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
