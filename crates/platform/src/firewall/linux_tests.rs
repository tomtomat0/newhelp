//! With tools that keep their rules in files, as the real ones answer.

use std::sync::Arc;

use super::*;
use crate::linuxutil::tests::fake_tool;

const FIREWALL_CMD: &str = r#"
d=$(dirname "$0")
[ -e $d/stopped ] && [ $(basename "$0") = firewall-cmd ] && exit 252
mode=running
[ $(basename "$0") = firewall-offline-cmd ] && mode=permanent
for a; do
    port=${a#*-port=}
    case $a in
    --permanent) mode=permanent ;;
    --zone=*) f=$d/$mode-${a#--zone=}; touch $f ;;
    --add-port=*) grep -qx $port $f || echo $port >> $f ;;
    --remove-port=*) grep -vx $port $f > $d/new; mv $d/new $f ;;
    --get-default-zone) echo home ;;
    --get-active-zones) printf 'home (default)\n  interfaces: eth0\nwork\n  interfaces: wlan0\ndocker\n  interfaces: docker0\n' ;;
    --list-all-zones) for z in block home work; do
        printf "$z\n  target: default\n  ports: $(cat $d/$mode-$z 2>/dev/null | tr '\n' ' ')\n  source-ports: \n\n"
    done ;;
    esac
done"#;

const UFW: &str = r#"
f=$(dirname "$0")/ufw-rules
touch $f
case "$1 $2" in
"status ") if [ -e $(dirname "$0")/inactive ]; then echo Status: inactive; else echo Status: active; fi ;;
"show added") echo "Added user rules (see 'ufw status' for running firewall):"; cat $f ;;
"allow "*) grep -v "allow $2" $f > $f.new; echo "ufw allow $2 comment '$4'" >> $f.new; mv $f.new $f ;;
"delete allow") grep -v "allow $3" $f > $f.new; mv $f.new $f ;;
esac"#;

struct Rig {
    dir: tempfile::TempDir,
    f: Firewall,
}

/// Processes 1 to 99 run, those from 100 on have ended.
fn rig(tools: &[(&str, &str)]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    for (name, script) in tools {
        fake_tool(dir.path(), name, script);
    }
    let me = rustix::process::geteuid().as_raw().to_string();
    let f = Firewall {
        tools: Tools::in_dir(dir.path()),
        holders: dir.path().join("holders"),
        trusted: Arc::new(move |uid| uid == me),
        runs: |pid, _| pid < 100,
    };
    Rig { dir, f }
}

impl Rig {
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.dir.path().join(name)).unwrap_or_default().trim().replace('\n', " ")
    }
    /// Whether the ports are open now and for good, in the zones "home" and
    /// "work" alike.
    #[track_caller]
    fn firewalld(&self) -> (bool, bool) {
        let [now, stays] = ["running", "permanent"].map(|mode| {
            let zones = ["home", "work"].map(|zone| self.read(&format!("{mode}-{zone}")));
            assert_eq!(zones[0], zones[1]);
            assert!(["", &ports("-").join(" ")].contains(&zones[0].as_str()), "{zones:?}");
            !zones[0].is_empty()
        });
        assert!(!self.dir.path().join("running-docker").exists());
        (now, stays)
    }
    fn holders(&self) -> usize {
        fs::read_dir(&self.f.holders).map_or(0, |d| d.count()).saturating_sub(1)
        // the lock
    }
}

fn ufw_rules(comment: &str) -> String {
    ports(":").map(|p| format!("ufw allow {p} comment '{comment}'")).join(" ")
}

#[test]
fn nothing_to_do_without_a_firewall() {
    let r = rig(&[]);
    r.f.allow(RULE_INSTALLED).unwrap();
    r.f.remove(RULE_INSTALLED).unwrap();
    r.f.remove_leftovers().unwrap();
    // They are there, but not in use.
    let r = rig(&[("firewall-cmd", FIREWALL_CMD), ("ufw", UFW)]);
    for off in ["stopped", "inactive"] {
        fs::write(r.dir.path().join(off), "").unwrap();
    }
    r.f.allow(RULE_INSTALLED).unwrap();
    r.f.allow(&rule_of(1, 1)).unwrap();
    assert_eq!((r.firewalld(), r.read("ufw-rules"), r.holders()), ((false, false), String::new(), 0));
}

#[test]
fn firewalld() {
    let r = rig(&[("firewall-cmd", FIREWALL_CMD), ("firewall-offline-cmd", FIREWALL_CMD)]);
    let (one, two) = (rule_of(1, 0xabc), rule_of(2, 7));
    // One-time helpers: until the last one ends.
    r.f.allow(&one).unwrap();
    r.f.allow(&two).unwrap();
    assert_eq!((r.firewalld(), r.holders()), ((true, false), 2));
    r.f.remove(&one).unwrap();
    assert_eq!((r.firewalld(), r.holders()), ((true, false), 1));
    r.f.remove(&two).unwrap();
    r.f.remove(&two).unwrap();
    assert_eq!((r.firewalld(), r.holders()), ((false, false), 0));
    // The installed program's stay after them, and theirs after its.
    r.f.allow(RULE_INSTALLED).unwrap();
    r.f.allow(RULE_INSTALLED).unwrap();
    r.f.allow(&one).unwrap();
    r.f.remove(&one).unwrap();
    assert_eq!(r.firewalld(), (true, true));
    r.f.allow(&one).unwrap();
    r.f.remove(RULE_INSTALLED).unwrap();
    assert_eq!(r.firewalld(), (true, false));
    r.f.remove(&one).unwrap();
    assert_eq!(r.firewalld(), (false, false));
    // One that ended without a word, beside one that runs.
    r.f.allow(&rule_of(100, 1)).unwrap();
    r.f.allow(&one).unwrap();
    r.f.remove_leftovers().unwrap();
    assert_eq!((r.firewalld(), r.holders()), ((true, false), 1));
    r.f.allow(&rule_of(100, 1)).unwrap();
    r.f.remove(&one).unwrap();
    assert_eq!(r.firewalld(), (false, false));
    r.f.allow(&rule_of(101, 1)).unwrap();
    r.f.remove_leftovers().unwrap();
    assert_eq!((r.firewalld(), r.holders()), ((false, false), 0));
    // An uninstall while firewalld is stopped.
    r.f.allow(RULE_INSTALLED).unwrap();
    fs::write(r.dir.path().join("stopped"), "").unwrap();
    r.f.remove(RULE_INSTALLED).unwrap();
    assert_eq!(r.firewalld(), (true, false));
}

#[test]
fn ufw() {
    let r = rig(&[("ufw", UFW)]);
    let (one, two, ended) = (rule_of(1, 0xabc), rule_of(2, 7), rule_of(100, 1));
    r.f.allow(&one).unwrap();
    r.f.allow(&two).unwrap();
    assert_eq!(r.read("ufw-rules"), ufw_rules(&one));
    r.f.remove(&one).unwrap();
    assert_eq!(r.read("ufw-rules"), ufw_rules(&two), "the one that still runs has it now");
    r.f.allow(RULE_INSTALLED).unwrap();
    r.f.remove(&two).unwrap();
    r.f.allow(&two).unwrap();
    r.f.remove_leftovers().unwrap();
    assert_eq!(r.read("ufw-rules"), ufw_rules(RULE_INSTALLED));
    r.f.remove(RULE_INSTALLED).unwrap();
    assert_eq!(r.read("ufw-rules"), ufw_rules(&two));
    r.f.remove(&two).unwrap();
    assert_eq!(r.read("ufw-rules"), "");
    // Left by one that ended, also before a restart that emptied /run.
    r.f.allow(&ended).unwrap();
    fs::remove_dir_all(&r.f.holders).unwrap();
    r.f.remove_leftovers().unwrap();
    assert_eq!(r.read("ufw-rules"), "");
    // The user's own rules are nobody else's business.
    let own = ufw_rules("mine") + "\nufw allow 22/tcp";
    fs::write(r.dir.path().join("ufw-rules"), own.replace(" ufw", "\nufw") + "\n").unwrap();
    for rule in [&one, RULE_INSTALLED] {
        r.f.allow(rule).unwrap();
        r.f.remove(rule).unwrap();
    }
    assert_eq!(r.read("ufw-rules"), own.replace('\n', " "));
}

#[test]
fn a_firewall_that_fails_is_an_error() {
    let r = rig(&[("firewall-cmd", "[ $1 = --state ] || { echo Error: ACCESS_DENIED >&2; exit 253; }")]);
    let e = r.f.allow(RULE_INSTALLED).unwrap_err();
    assert!(format!("{e:#}").contains("ACCESS_DENIED"), "{e:#}");
    // Someone else's folder in the place of the helpers' files.
    let mut r = rig(&[("ufw", UFW)]);
    fs::create_dir(&r.f.holders).unwrap();
    r.f.trusted = Arc::new(|_| false);
    assert!(r.f.allow(&rule_of(1, 1)).is_err());
    assert_eq!(r.read("ufw-rules"), "");
}

#[test]
fn answers() {
    assert_eq!(lan_zones("public\n", ""), ["public"]);
    assert_eq!(
        lan_zones("public\n", "FedoraWorkstation\n  interfaces: enp1s0\nlibvirt\n  interfaces: virbr0\n\n"),
        ["public", "FedoraWorkstation"]
    );
    let zone = |ports: &str| format!("public (default, active)\n  target: default\n  ports: {ports}\n  protocols: \n");
    let ours = ["47821-47822/udp".to_string(), "47823-47838/tcp".into()];
    let open = |ports: &str| zones_with(&zone(ports), &ours) == ["public"];
    assert!(open("47823-47838/tcp 47821-47822/udp") && open("22/tcp 47000-48000/tcp 47820-47822/udp"));
    assert!(open("47821/udp 47822/udp 47823-47830/tcp 47831-47838/tcp"));
    assert!(!open("") && !open("47821-47838/tcp") && !open("47821/udp 47823-47838/tcp"));

    let added = "Added user rules\nufw allow 80/tcp\nufw allow 47821:47822/udp comment 'x y'\nufw deny 1:2/tcp";
    assert_eq!(ufw_comment(added, "47821:47822/udp"), Some("x y"));
    assert_eq!(ufw_comment(added, "80/tcp"), Some(""));
    assert_eq!(ufw_comment(added, "80/t"), None);
    assert_eq!(ufw_comment(added, "1:2/tcp"), None);

    assert_eq!(owner(&rule_of(42, 0x1dc)), Some((42, 0x1dc)));
    assert_eq!(owner(RULE_INSTALLED).or(owner(RULE_ONE_TIME)), None);
    assert_eq!(owner(&one_time_rule()).unwrap().0, std::process::id());
}
