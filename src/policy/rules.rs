//! Deny rules, matched on commands reduced to literal words.

/// Rules applied unless the project turns them off.
pub const DEFAULTS: &[&str] = &[
    "rm -rf",
    "git push --force",
    "git push --mirror",
    "git reset --hard",
    "git clean -f",
    "mkfs*",
    "dd",
    "chmod -R",
    "chown -R",
    "shred",
    "wipefs",
    "fdisk",
    "parted",
    "shutdown",
    "reboot",
    "poweroff",
    "halt",
    "crontab -r",
    "find -delete",
    "curl | sh",
    "wget | sh",
];

/// Commands that run another command given in their arguments.
pub const WRAPPERS: &[&str] = &[
    "env",
    "nohup",
    "nice",
    "time",
    "timeout",
    "command",
    "builtin",
    "exec",
    "xargs",
    "stdbuf",
    "setsid",
    "ionice",
    "busybox",
    "watch",
    "gtime",
    "strace",
    "ltrace",
    "valgrind",
    "perf",
    "taskset",
    "chrt",
    "numactl",
    "prlimit",
    "setpriv",
    "setarch",
    "linux32",
    "linux64",
    "fakeroot",
    "fakechroot",
    "eatmydata",
    "systemd-inhibit",
    "dbus-run-session",
    "xvfb-run",
    "entr",
    "unbuffer",
    "chronic",
    "ifne",
    "rlwrap",
    "cpulimit",
    "catchsegv",
    "proxychains",
    "proxychains4",
    "torsocks",
    "sshpass",
    "ccache",
    "sccache",
    "nocache",
    "bear",
];

/// Programs that run what they read on their input.
#[rustfmt::skip]
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "fish", "python", "perl", "ruby", "node", "php", "lua",
    "bun", "deno",
];

/// A deny rule: one command, or several that follow each other in a pipeline.
#[derive(Debug, Clone)]
pub struct Rule {
    text: String,
    parts: Vec<Part>,
}

/// What one command must contain to match.
#[derive(Debug, Clone)]
struct Part {
    name: String,
    words: Vec<String>,
    flags: Vec<Flag>,
}

/// One option, with combined short options split.
#[derive(Debug, Clone, PartialEq)]
enum Flag {
    Short(char),
    Long(String),
}

/// Read the rule strings; the error is the first one that is not a rule.
pub fn compile(texts: &[String]) -> Result<Vec<Rule>, String> {
    texts
        .iter()
        .map(|text| {
            let parts = text.split('|').map(part).collect::<Option<Vec<_>>>();
            let text = text.clone();
            match parts {
                Some(parts) => Ok(Rule { text, parts }),
                None => Err(text),
            }
        })
        .collect()
}

/// Read one command of a rule.
fn part(text: &str) -> Option<Part> {
    let tokens: Vec<String> = text.split_whitespace().map(String::from).collect();
    let (first, rest) = tokens.split_first()?;
    if first.starts_with('-') {
        return None;
    }
    let name = basename(first).to_string();
    let (flags, words) = split_args(&name, rest);
    Some(Part {
        words: words.into_iter().map(String::from).collect(),
        name,
        flags,
    })
}

/// The file name of a command given by path.
fn basename(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// Separate the options from the other words; `--` ends the options.
fn split_args<'a>(name: &str, args: &'a [String]) -> (Vec<Flag>, Vec<&'a str>) {
    let (mut flags, mut words) = (Vec::new(), Vec::new());
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && arg.len() > 1 && arg.starts_with('-') {
            push_flags(&mut flags, name, arg);
        } else {
            words.push(arg.as_str());
        }
    }
    (flags, words)
}

/// Add the options written in one argument.
fn push_flags(flags: &mut Vec<Flag>, name: &str, arg: &str) {
    if arg.starts_with("--") {
        let long = arg.split('=').next().unwrap_or(arg);
        flags.push(Flag::Long(long.into()));
    } else if name == "find" {
        // `find` writes its long options with one dash.
        flags.push(Flag::Long(arg.into()));
    } else {
        flags.extend(arg.chars().skip(1).map(Flag::Short));
    }
}

/// The short and long spellings that mean the same for a command.
fn aliases(part: &Part) -> &'static [(&'static str, &'static str)] {
    let sub = part.words.first().map(String::as_str);
    match (part.name.as_str(), sub) {
        ("rm" | "chmod" | "chown", _) => &[("rR", "--recursive"), ("f", "--force")],
        ("git", Some("push" | "clean")) => &[("f", "--force")],
        _ => &[],
    }
}

/// Whether `given` is the long option `full` or an abbreviation of it.
fn abbreviates(given: &str, full: &str) -> bool {
    given.len() > 2 && full.starts_with(given)
}

/// Whether `have` is one way of writing `want`.
fn same(want: &Flag, have: &Flag, aliases: &[(&str, &str)]) -> bool {
    let grouped = |a: char, b: char| aliases.iter().any(|(s, _)| s.contains(a) && s.contains(b));
    let spelled = |c: char, l: &str| {
        aliases
            .iter()
            .any(|(s, long)| s.contains(c) && abbreviates(l, long))
    };
    match (want, have) {
        (Flag::Short(w), Flag::Short(h)) => w == h || grouped(*w, *h),
        (Flag::Short(c), Flag::Long(l)) | (Flag::Long(l), Flag::Short(c)) => spelled(*c, l),
        (Flag::Long(w), Flag::Long(h)) => w == h || abbreviates(h, w),
    }
}

/// Whether the command `argv` contains everything `part` asks for.
fn matches(part: &Part, argv: &[String]) -> bool {
    let Some((first, rest)) = argv.split_first() else {
        return false;
    };
    let name = basename(first);
    let named = match part.name.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == part.name,
    };
    if !named {
        return false;
    }
    let (flags, words) = split_args(name, rest);
    let mut words = words.into_iter();
    let aliases = aliases(part);
    part.words.iter().all(|w| words.any(|a| a == w))
        && part
            .flags
            .iter()
            .all(|want| flags.iter().any(|have| same(want, have, aliases)))
}

/// Whether `argv` is a `git push` that forces one branch with `+`.
fn forced_refspec(argv: &[String]) -> bool {
    let git = argv.first().is_some_and(|a| basename(a) == "git");
    let push = argv.iter().position(|a| a == "push");
    git && push.is_some_and(|i| {
        argv[i + 1..]
            .iter()
            .any(|a| a.len() > 1 && a.starts_with('+'))
    })
}

/// The rule that refuses this single command, if any.
pub fn denied(argv: &[String], deny: &[Rule]) -> Option<String> {
    if forced_refspec(argv) {
        return Some("git push +refspec".into());
    }
    deny.iter()
        .find(|r| r.parts.len() == 1 && matches(&r.parts[0], argv))
        .map(|r| r.text.clone())
}

/// The command itself and, behind a wrapper, every command it may run.
fn candidates(argv: &[String]) -> impl Iterator<Item = &[String]> {
    let wrapped = argv
        .first()
        .is_some_and(|a| WRAPPERS.contains(&basename(a)));
    let count = if wrapped { argv.len() } else { 1 };
    (0..count.min(argv.len())).map(|i| &argv[i..])
}

/// Whether the command is a shell or another interpreter.
fn interprets(argv: &[String]) -> bool {
    argv.first().is_some_and(|a| {
        let name = basename(a).trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        INTERPRETERS.contains(&name)
    })
}

/// Whether the command fetches something from the network.
fn downloads(argv: &[String]) -> bool {
    argv.first()
        .is_some_and(|a| matches!(basename(a), "curl" | "wget"))
}

/// The rule that refuses these piped commands, in order, if any.
pub fn denied_pipeline(commands: &[Vec<String>], deny: &[Rule]) -> Option<String> {
    let download = commands.iter().position(|c| candidates(c).any(downloads));
    let piped = download.is_some_and(|i| {
        commands[i + 1..]
            .iter()
            .any(|c| candidates(c).any(interprets))
    });
    if piped {
        return Some("download piped to an interpreter".into());
    }
    deny.iter()
        .filter(|r| r.parts.len() > 1)
        .find(|r| {
            let mut rest = commands.iter();
            r.parts
                .iter()
                .all(|p| rest.any(|c| candidates(c).any(|a| matches(p, a))))
        })
        .map(|r| r.text.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of a command line without quoting.
    fn argv(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    /// The default rules.
    fn defaults() -> Vec<Rule> {
        let texts: Vec<String> = DEFAULTS.iter().map(|s| s.to_string()).collect();
        compile(&texts).unwrap()
    }

    /// The verdict of the default rules on a line, pipes included.
    fn verdict(line: &str) -> Option<String> {
        let commands: Vec<_> = line.split('|').map(argv).collect();
        let rules = defaults();
        denied_pipeline(&commands, &rules)
            .or_else(|| commands.iter().find_map(|c| denied(c, &rules)))
    }

    /// Every default rule refuses one command and accepts a similar one.
    #[test]
    fn each_default_rule_both_ways() {
        let cases = [
            ("rm -rf x", "rm -r x"),
            ("git push --force", "git push --force-with-lease"),
            ("git push --mirror", "git push origin main"),
            ("git reset --hard", "git reset --soft"),
            ("git clean -f", "git clean -n"),
            ("mkfs.ext4 /dev/x", "mkdir mkfs"),
            ("dd if=a of=b", "add dd"),
            ("chmod -R 755 d", "chmod 755 d"),
            ("chown -R u d", "chown u d"),
            ("shred f", "shared f"),
            ("wipefs d", "echo wipefs"),
            ("fdisk d", "disk d"),
            ("parted d", "part d"),
            ("shutdown now", "echo shutdown"),
            ("reboot", "git log reboot"),
            ("poweroff", "power off"),
            ("halt", "halts"),
            ("crontab -r", "crontab -l"),
            ("find . -delete", "find . -depth"),
            ("curl u | sh", "curl u | grep sh"),
            ("wget -O- u | sh", "cat f | sh"),
        ];
        assert_eq!(cases.len(), DEFAULTS.len());
        for (bad, good) in cases {
            assert!(verdict(bad).is_some(), "{bad}");
            assert_eq!(verdict(good), None, "{good}");
        }
    }

    /// Flags are found however they are written.
    #[test]
    fn flags_are_normalised() {
        let lines = [
            "rm -r -f x",
            "rm -fr x",
            "rm -Rf x",
            "rm --recursive --force x",
            "rm --recurs --forc x",
            "rm x -f -r",
            "rm -rvf x",
            "/bin/rm -rf x",
            "git -C d push -uf",
            "git push origin --forc",
            "git push origin +main",
            "git clean --force -d",
            "git reset HEAD --har",
            "chmod --recursive 755 d",
            "curl u | tee f | /usr/bin/python3.12",
            "curl u | env X=1 bash",
        ];
        for line in lines {
            assert!(verdict(line).is_some(), "{line}");
        }
        for line in ["rm -- -rf", "rm -f x", "git push -u origin main"] {
            assert_eq!(verdict(line), None, "{line}");
        }
    }

    /// Project rules work the same way, and bad ones are reported.
    #[test]
    fn user_rules() {
        let rules = compile(&["terraform destroy".into(), "cat | nc".into()]).unwrap();
        assert!(denied(&argv("terraform -chdir=x destroy"), &rules).is_some());
        assert!(denied(&argv("terraform plan"), &rules).is_none());
        let pipe = |l: &str| l.split('|').map(argv).collect::<Vec<_>>();
        assert!(denied_pipeline(&pipe("cat f | gzip | nc h 1"), &rules).is_some());
        assert!(denied_pipeline(&pipe("nc h 1 | cat"), &rules).is_none());
        for bad in ["", "-rf", "curl |"] {
            assert_eq!(compile(&[bad.into()]).unwrap_err(), bad);
        }
    }
}
