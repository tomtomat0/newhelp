//! The commands that only read, each with the options and arguments that keep
//! it so. Nothing is listed for being harmful: what is not listed is refused.

use super::{
    assignable, is_locale, is_name, paths,
    programs::{awk_only_computes, sed_only_edits},
    Arg, Piece, Text,
};
use std::sync::LazyLock;

type Result<T = ()> = super::Result<T>;

/// A command: its name (or several), short options, long options, arguments
/// and what it needs. Options and arguments that are not here are refused.
///
/// Short options are clusters of letters that take no value, or `x:KIND` for
/// one that takes a value (attached or the next word), `x?KIND` for one that
/// takes it only if attached. `#` is a number as an option (`-5`), a word that
/// starts with a dash is a whole option of its own (`-short`).
///
/// Long options are `name`, `name=KIND` or `name?KIND` (only after a `=`). A
/// shortened long option is refused, as another version may know two.
///
/// Arguments are kinds, one each; `KIND*` for any number, `KIND+` for at least
/// one, `KIND?` for one or none.
///
/// The last column has options of which one must be there (`-` if none).
struct Row(&'static str, &'static str, &'static str, &'static str, &'static str);

/// What a value or an argument may be.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Anything; the command does nothing with it but show or compare it.
    Text,
    /// A number, perhaps with a unit.
    Num,
    /// A plain word (letters, digits and `_ . : , @ % = + - /`).
    Word,
    /// The name of another computer, known here: a name made of other data
    /// would tell that data to whoever answers for it.
    Host,
    /// Seconds between two packets, not under 0.2.
    Pause,
    /// A path whose name, size, owner … are looked at.
    Look,
    /// A file that is read.
    Read,
    /// The same, with an ending of gzip's.
    Zipped,
    /// A file, or a folder of which everything is read, but no links in it.
    Tree,
    /// A file, or a folder in which files are read, also where links lead.
    Compared,
    /// A disk's device file.
    Disk,
    /// `+FORMAT` for date.
    Format,
    /// A date as GNU's date reads it. One that begins with `TZ="…"` opens the
    /// file named there.
    Date,
    /// Which connections ss shows, all of it known here: it looks up names of
    /// other computers in it (see `Host`).
    Filter,
    /// What a kernel module is called.
    Module,
    /// Numbers of processes.
    Pids,
    /// A user for ps: a number or root, which every PC knows. (For another it
    /// would understand all of its options in the old way of BSD, where e
    /// shows every process's environment.)
    PsUser,
    /// The columns of ps.
    PsColumns,
    /// Which log of a disk smartctl shows.
    SmartLog,
    /// A match of journalctl's, or the number after -b.
    Match,
    /// How many lines journalctl shows. What is no number it takes for the next
    /// option.
    Lines,
}

const NONE: &str = "";

#[rustfmt::skip]
const ROWS: &[Row] = &[
    // --- Files ---
    Row("ls", "aAbBcCdfFgGhHiklLmnNopqQrRsStuUvxXZ1 I:text T:num w:num",
        "all almost-all author escape block-size=text color?word classify?word directory dereference \
         dereference-command-line full-time group-directories-first hide=text human-readable si inode ignore=text \
         format=word kibibytes literal no-group indicator-style=word numeric-uid-gid quote-name quoting-style=word \
         reverse recursive size sort=word time=word time-style=text width=num zero file-type", "look*", ""),
    Row("cat", "AbeEnstTuv", "show-all number number-nonblank show-ends show-nonprinting show-tabs squeeze-blank",
        "read*", ""),
    Row("head", "qvz n:num c:num #", "lines=num bytes=num quiet silent verbose zero-terminated", "read*", ""),
    Row("tail", "qvz n:num c:num #", "lines=num bytes=num quiet silent verbose zero-terminated", "read*", ""),
    Row("wc", "cmlwL", "bytes chars lines words max-line-length total=word", "read*", ""),
    Row("nl", "p b:text i:num n:word s:text v:num w:num", NONE, "read*", ""),
    Row("cut", "nsz b:text c:text d:text f:text",
        "bytes=text characters=text fields=text delimiter=text output-delimiter=text complement only-delimited \
         zero-terminated", "read*", ""),
    Row("tr", "cCdst", "complement delete squeeze-repeats truncate-set1", "text text?", ""),
    // Not -o, -T and --compress-program, nor --files0-from.
    Row("sort", "bdfghiMnrRVcCmsuz k:text t:text",
        "ignore-leading-blanks dictionary-order ignore-case general-numeric-sort human-numeric-sort month-sort \
         numeric-sort reverse random-sort version-sort check merge stable unique zero-terminated key=text \
         field-separator=text", "read*", ""),
    // The second file would be written.
    Row("uniq", "cdDiuz f:num s:num w:num",
        "count repeated all-repeated?word unique ignore-case zero-terminated skip-fields=num skip-chars=num \
         check-chars=num", "read?", ""),
    Row("comm", "123z", "check-order nocheck-order output-delimiter=text total zero-terminated", "read read", ""),
    Row("paste", "sz d:text", "serial delimiters=text zero-terminated", "read*", ""),
    Row("fold", "bs w:num", "bytes spaces width=num", "read*", ""),
    Row("column", "txJ s:text o:text c:num N:text R:text H:text",
        "table separator=text output-separator=text table-columns=text table-right=text json", "read*", ""),
    Row("rev", NONE, NONE, "read*", ""),
    // None of its arguments may start with @, see check_file: so no option with
    // a word as its value.
    Row("strings", "a n:num", "all bytes=num", "read+", ""),
    Row("hexdump", "Cbcdovx n:num s:num", "canonical length=num skip=num no-squeezing", "read*", ""),
    Row("od", "bcdosxv A:word t:word N:num j:num w?num", "address-radix=word format=word read-bytes=num skip-bytes=num",
        "read*", ""),
    // The second file would be written, or what -r makes of the first.
    Row("xxd", "bpiu l:num s:num g:num c:num", NONE, "read?", ""),
    Row("base64", "di w:num", "decode ignore-garbage wrap=num", "read?", ""),
    // Not -c, which reads the files a list names.
    Row("md5sum", "btz", "tag binary text zero", "read*", ""),
    Row("sha1sum", "btz", "tag binary text zero", "read*", ""),
    Row("sha256sum", "btz", "tag binary text zero", "read*", ""),
    Row("sha512sum", "btz", "tag binary text zero", "read*", ""),
    Row("cmp", "lsb", "verbose silent quiet print-bytes", "read read", ""),
    // Of two folders it reads what is in them.
    Row("diff", "uqiwbByscaEZt U:num C:num W:num",
        "brief unified?num context?num side-by-side suppress-common-lines ignore-case ignore-all-space \
         ignore-space-change ignore-blank-lines report-identical-files width=num color?word text", "compared compared", ""),
    // Not -C, which writes a file, nor -f, -m and -s, which reads devices.
    Row("file", "bihkLNr", "brief mime mime-type mime-encoding dereference no-dereference keep-going extension raw",
        "read+", ""),
    Row("stat", "Lft c:text", "dereference file-system terse format=text printf=text", "look+", ""),
    Row("readlink", "femnqsvz",
        "canonicalize canonicalize-existing canonicalize-missing no-newline quiet silent verbose zero", "look+", ""),
    Row("realpath", "emLPqsz",
        "canonicalize-existing canonicalize-missing logical physical quiet strip no-symlinks zero relative-to=look \
         relative-base=look", "look+", ""),
    Row("basename", "az s:text", "multiple suffix=text zero", "text*", ""),
    Row("dirname", "z", "zero", "text*", ""),
    Row("du", "abchHklmsSxLP0 d:num B:text t:text",
        "all apparent-size bytes total dereference human-readable si one-file-system summarize separate-dirs \
         max-depth=num block-size=text exclude=text threshold=text time?word time-style=text inodes null",
        "look*", ""),
    // Not -o and -R, which write files.
    Row("tree", "adfixpshDugCnFQNqvtcUr L:num P:text I:text",
        "noreport dirsfirst du prune si inodes device matchdirs ignore-case charset=word timefmt=text", "look*", ""),
    Row("getfacl", "acdestpnRLP", "access default omit-header all-effective tabular absolute-names numeric recursive",
        "look+", ""),
    Row("lsattr", "RVadlpv", NONE, "look*", ""),
    Row("getcap", "rvn", NONE, "look+", ""),
    // Without one of the usual endings it looks for a file with it.
    Row("zcat", NONE, NONE, "zipped+", ""),
    Row("locate", "bceiwr0 l:num n:num", "basename count existing ignore-case limit=num null regex wholename",
        "text+", ""),
    // --- Text ---
    Row("seq", "w s:text f:text", "separator=text format=text equal-width", "num+", ""),
    Row("true", NONE, NONE, NONE, ""),
    Row("false", NONE, NONE, NONE, ""),
    Row("sleep", NONE, NONE, "num+", ""),
    Row("jq", "rcsnaeSMCjR", "raw-output compact-output slurp null-input ascii-output exit-status sort-keys \
         monochrome-output color-output join-output raw-input tab indent=num", "jq read*", ""),
    // Without a command it shows the words it reads.
    Row("xargs", "0r n:num", "null no-run-if-empty max-args=num", NONE, ""),
    Row("bc", "l", "mathlib", NONE, ""),
    // --- The system ---
    // Not -s, nor a date to set.
    Row("date", "uR I?word d:date r:look",
        "utc universal rfc-email rfc-3339=word iso-8601?word date=date reference=look", "format?", ""),
    Row("cal", "13jmsy", NONE, "num*", ""),
    Row("uname", "asnrvmpio",
        "all kernel-name nodename kernel-release kernel-version machine processor hardware-platform operating-system",
        NONE, ""),
    // Not a name to set, -F or -b.
    Row("hostname", "sfiIAd", "short fqdn long all-fqdns all-ip-addresses ip-address domain", NONE, ""),
    Row("hostid", NONE, NONE, NONE, ""),
    Row("arch", NONE, NONE, NONE, ""),
    Row("nproc", NONE, "all ignore=num", NONE, ""),
    Row("uptime", "ps", "pretty since", NONE, ""),
    Row("free", "bkmghtlwv s:num c:num",
        "bytes kibi mebi gibi tebi kilo mega giga tera human si wide total lohi count=num seconds=num", NONE, ""),
    Row("df", "ahHiklPT B:text t:word x:word",
        "all block-size=text human-readable si inodes local portability print-type total type=word exclude-type=word \
         output?word", "look*", ""),
    Row("lsb_release", "adrcis", "all description release codename id short", NONE, ""),
    Row("getconf", "a", NONE, "word*", ""),
    Row("locale", "akc", "all-locales", "word*", ""),
    Row("printenv", "0", "null", "word*", ""),
    Row("ulimit", "aSH", NONE, NONE, "a"),
    Row("systemd-detect-virt", "cvrq", "container vm chroot quiet", NONE, ""),
    Row("getenforce", NONE, NONE, NONE, ""),
    Row("sestatus", "bv", NONE, NONE, ""),
    Row("aa-status", NONE, "enabled profiled enforced complaining json pretty-json", NONE, ""),
    Row("mokutil", NONE, "sb-state", NONE, "sb-state"),
    Row("efibootmgr", "v", "verbose", NONE, ""),
    // Not without -p: it writes its cache.
    Row("ldconfig", "p", "print-cache", NONE, "p print-cache"),
    Row("update-alternatives", NONE, "display=word list=word query=word get-selections", NONE,
        "display list query get-selections"),
    // --- People ---
    Row("id", "augGnrzZ", "user group groups name real zero context", "text*", ""),
    Row("groups", NONE, NONE, "text*", ""),
    Row("whoami", NONE, NONE, NONE, ""),
    Row("users", NONE, NONE, NONE, ""),
    Row("logname", NONE, NONE, NONE, ""),
    Row("w", "hsifo", "no-header short from", "word?", ""),
    Row("who", "abdHlmpqrstTuw", "all boot count heading login message mesg process runlevel short time users", NONE, ""),
    // Not -f, a file of another place.
    Row("last", "FiRwx# n:num s:text t:text p:text", "fulltimes ip nohostname fullnames system limit=num since=text \
         until=text present=text", "word*", ""),
    // Not -C and -S, which change the records.
    Row("lastlog", "u:word t:num b:num", "user=word time=num before=num", NONE, ""),
    // --- Processes ---
    Row("pgrep", "lafxcnovgiw d:text u:word U:word G:word P:pids s:num t:word",
        "list-name list-full full exact count newest oldest inverse ignore-case euid=word uid=word parent=pids \
         terminal=word delimiter=text", "text?", ""),
    Row("pidof", "sxq o:word", "single-shot", "text*", ""),
    Row("pstree", "aAclnpsuUgtTZ", "arguments ascii long numeric-sort show-pids show-parents uid-changes unicode",
        "word?", ""),
    // Only for one look, as text.
    Row("top", "bcHiS n:num d:num o:word p:pids u:word w?num 1 e:word E:word", NONE, "num?", "b&n"),
    Row("vmstat", "adDmnstwf S:word", "active slabs stats disk timestamp wide unit=word", "num num?", ""),
    Row("iostat", "cdhkmtxyzNs", "human", "word*", ""),
    Row("mpstat", "AuT P:word", NONE, "num*", ""),
    Row("lsof", "nPablRtU i?word p:word u:word c:text d:word F?word", NONE, "look*", ""),
    Row("ipcs", "amqstcplu", NONE, NONE, ""),
    // --- Services and logs ---
    Row("dmesg", "TkxrueJPtdH l:word f:word L?word",
        "ctime human kernel userspace decode raw reltime json nopager notime show-delta level=word facility=word color?word \
         time-format=word since=text until=text", NONE, ""),
    // Not -m, -D, --root and the like, nor --vacuum-…, --rotate, --flush, --sync, --cursor-file.
    Row("journalctl", "aeklmqrxNb?word # n:lines o:word p:word u:text t:text S:text U:text g:text F:word",
        "all pager-end no-pager no-hostname no-full full quiet reverse catalog utc system user dmesg list-boots \
         disk-usage fields no-tail boot?word lines?lines output=word output-fields=text priority=word unit=text \
         user-unit=text identifier=text since=text until=text grep=text case-sensitive?word facility=word field=word \
         show-cursor header", "match*", ""),
    Row("systemd-cgls", "al", "no-pager all full", NONE, ""),
    Row("crontab", "l u:word", NONE, NONE, "l"),
    Row("atq", NONE, NONE, NONE, ""),
    // --- Disks ---
    Row("lsblk", "abdDfiJlmnOpPrStTsz e:word I:word o:text x:word M",
        "all bytes nodeps discard fs ascii json list merge perms noheadings output=text output-all paths pairs raw \
         scsi topology tree?word sort=word exclude=word include=word inverse noempty zoned", "disk*", ""),
    Row("blkid", "pi o:word s:word L:text U:text t:text", "output=word match-tag=word label=text uuid=text", "disk*", ""),
    Row("findmnt", "abcDfiJklmnPrRsuUv d:word o:text O:text S:text t:word T:look M:look",
        "all ascii canonicalize df json kernel list noheadings pairs raw submounts fstab mtab invert first-only \
         notruncate direction=word output=text options=text source=text types=word target=look mountpoint=look real \
         pseudo bytes", "look*", ""),
    Row("mount", "lv t:word", "show-labels verbose types=word", NONE, ""),
    Row("mountpoint", "qdx", "quiet nofollow fs-devno devno", "look", ""),
    Row("swapon", "s", "show?text summary noheadings raw bytes", NONE, "s summary show"),
    Row("zramctl", "nr o:text", "noheadings raw bytes output=text output-all", NONE, ""),
    Row("fdisk", "lx o:text", "list list-details bytes output=text", "disk*", "l list"),
    Row("sfdisk", "ldJ", "list dump json", "disk*", "l list d dump J json"),
    // Not -t and -s, which start tests and change settings.
    Row("smartctl", "aiHAcx d:word l:smartlog n:word q:word j",
        "all info health attributes capabilities xall scan scan-open device=word log=smartlog nocheck=word \
         quietmode=word json?word", "disk*", ""),
    Row("hdparm", "iIg", NONE, "disk+", "i I g"),
    Row("tune2fs", "l", NONE, "disk", "l"),
    Row("mdadm", "D", "detail scan", "disk*", "D detail"),
    Row("pvs", "av o:word O:word", "all noheadings units=word options=word sort=word", "text*", ""),
    Row("vgs", "av o:word O:word", "all noheadings units=word options=word sort=word", "text*", ""),
    Row("lvs", "av o:word O:word", "all noheadings units=word options=word sort=word", "text*", ""),
    // --- Hardware ---
    Row("lscpu", "abcJxyB e?word p?word", "all online offline json hex physical output-all bytes caches?word \
         extended?word parse?word", NONE, ""),
    Row("lsmem", "abJnPr o:text", "all bytes json noheadings pairs raw output=text output-all summary?word", NONE, ""),
    Row("lspci", "vnkmtDbPx s:word d:word", NONE, NONE, ""),
    Row("lsusb", "vt s:word d:word", "verbose tree", NONE, ""),
    Row("lsmod", NONE, NONE, NONE, ""),
    Row("modinfo", "adlpn0 F:word k:word", "author description license parameters filename null field=word", "module+", ""),
    // Not -dump, -X, -enable and -disable.
    Row("lshw", "-short -businfo -json -xml -html -sanitize -numeric -quiet -notime c:word C:word -class:word -c:word",
        NONE, NONE, ""),
    // Not --dump-bin and --from-dump.
    Row("dmidecode", "qu s:word t:word", "quiet dump string=word type=word no-sysfs", NONE, ""),
    Row("sensors", "Aufj", "no-adapter fahrenheit", "word*", ""),
    Row("acpi", "Vbatcips", "everything battery ac-adapter thermal cooling details show-empty", NONE, ""),
    Row("upower", "edi:word", "enumerate dump show-info=word", NONE, "e d i enumerate dump show-info"),
    Row("aplay", "lL", "list-devices list-pcms", NONE, "l L list-devices list-pcms"),
    Row("arecord", "lL", "list-devices list-pcms", NONE, "l L list-devices list-pcms"),
    Row("nvidia-smi", "Lq d:word i:word", "list-gpus query query-gpu=word format=word display=word id=word", NONE, ""),
    Row("lpstat", "adDprRstvW:word", NONE, "word*", ""),
    Row("lpq", "al P:word", NONE, NONE, ""),
    // --- Network ---
    // Not -K, which ends connections, nor -D and -F, which are files.
    Row("ss", "tulnpaxwsemio46HrO0dSV A:word f:word",
        "tcp udp listening numeric processes all unix raw summary extended memory info options ipv4 ipv6 no-header \
         resolve oneline query=word family=word", "filter*", ""),
    Row("netstat", "tulnpraisexwgovWN46",
        "tcp udp listening numeric programs route all interfaces statistics extend unix raw groups timers verbose wide \
         numeric-hosts numeric-ports", NONE, ""),
    Row("arp", "anev i:word", "numeric verbose device=word", "host?", ""),
    Row("route", "nev46", "numeric extend verbose", NONE, ""),
    Row("ifconfig", "asv", NONE, "word?", ""),
    Row("iwconfig", NONE, NONE, "word?", ""),
    // Options that show; those that set are capital letters or have another name.
    Row("ethtool", "ikSgaclPTn", "driver show-features statistics show-ring show-pause show-coalesce show-channels \
         show-permaddr show-eee", "word", ""),
    Row("ping", "nqO46 c:num w:num W:num i:pause t:num I:word", NONE, "host", "c w"),
    Row("ping6", "nqO c:num w:num W:num i:pause t:num I:word", NONE, "host", "c w"),
    Row("traceroute", "nIT46 m:num w:num q:num", NONE, "host", ""),
    Row("tracepath", "nb46 m:num", NONE, "host", ""),
    Row("mtr", "rwnbzo46T c:num i:pause", "report report-wide no-dns show-ips report-cycles=num", "host",
        "r report w report-wide"),
    Row("host", "av46 t:word W:num", NONE, "host host?", ""),
    // Without -p it reads commands, some of which write files.
    Row("ntpq", "pn", "peers numeric", NONE, "p peers"),
    Row("rfkill", "Jnr", "json noheadings raw", "rfkill word*", ""),
    Row("iptables", "nvx L S t:word", "list list-rules line-numbers numeric verbose exact table=word", "word?",
        "L S list list-rules"),
    Row("ip6tables", "nvx L S t:word", "list list-rules line-numbers numeric verbose exact table=word", "word?",
        "L S list list-rules"),
    Row("iptables-save", "c t:word", "counters table=word", NONE, ""),
    Row("ip6tables-save", "c t:word", "counters table=word", NONE, ""),
    // --- Packages ---
    Row("dpkg", "lLsSpC", "list listfiles status search print-avail print-architecture print-foreign-architectures audit \
         get-selections no-pager", "text*", ""),
    Row("dpkg-query", "lLsSWp f:text", "list listfiles status search show print-avail showformat=text no-pager", "text*", ""),
    // Its store is asked about what follows, so that must be known.
    Row("snap", NONE, "all", "snap word*", ""),
    // --- Containers ---
    Row("docker", "aqsn:num", "all quiet size no-trunc last=num", "docker word*", ""),
];

/// Those whose first argument says what to do: name, the words that only read
/// (`x/N`: with at most N more arguments), whether none is fine too, options.
struct Verbs(&'static str, &'static str, bool, &'static str, &'static str);

#[rustfmt::skip]
const VERBS: &[Verbs] = &[
    // Not -H and -M (another computer), --root and --image, nor help, which
    // opens a pager.
    Verbs("systemctl", "status list-units list-unit-files list-timers list-sockets list-paths list-automounts \
          list-dependencies list-jobs is-active is-enabled is-failed is-system-running show cat get-default/0", true,
          "alq n:num o:word p:word P:word t:word T",
          "all full quiet no-pager no-legend plain failed reverse before after recursive show-types value user system \
           state=word type=word lines=num output=word property=word legend=word timestamp=word"),
    Verbs("loginctl", "list-sessions list-users list-seats session-status user-status seat-status show-session \
          show-user show-seat", true, "al n:num o:word p:word P:word",
          "all full no-pager no-legend value lines=num output=word property=word"),
    Verbs("timedatectl", "status/0 show/0 list-timezones/0 timesync-status/0 show-timesync/0", true, "a p:word P:word",
          "all no-pager value property=word"),
    Verbs("localectl", "status/0 list-locales/0 list-keymaps/0", true, "l", "no-pager full"),
    // Hostname, chassis, location … set what is given.
    Verbs("hostnamectl", "status/0", true, NONE, "static transient pretty json=word"),
    Verbs("networkctl", "list status lldp", true, "aln:num", "all full no-pager no-legend stats lines=num"),
    Verbs("resolvectl", "status statistics/0 query dns/1 domain/1 dnssec/1 dnsovertls/1 llmnr/1 mdns/1 nta/1 \
          default-route/1", true, "46i:word", "no-pager legend=word interface=word"),
    Verbs("bootctl", "status/0 list/0", true, NONE, "no-pager"),
    Verbs("coredumpctl", "list", true, "rn:num", "no-pager no-legend reverse since=text until=text json=word"),
    Verbs("systemd-analyze", "time/0 blame/0 critical-chain", true, NONE, "no-pager"),
    Verbs("busctl", "list/0", true, NONE, "no-pager no-legend acquired unique activatable full"),
    Verbs("apt", "list show policy search depends rdepends", false, "an",
          "installed upgradable all-versions names-only all-names full"),
    Verbs("apt-cache", "show showpkg policy search depends rdepends madison stats/0", false, "afn",
          "installed names-only all-versions full no-all-versions"),
    Verbs("apt-mark", "showhold showmanual showauto showinstall", false, NONE, NONE),
    Verbs("flatpak", "list info remotes", false, "ad", "app runtime all user system show-details columns=word"),
    Verbs("ufw", "status/1", false, NONE, NONE),
    Verbs("firewall-cmd", "", true, NONE, "state list-all list-services list-ports list-interfaces list-sources \
          list-all-zones get-active-zones get-default-zone get-zones get-services zone=word permanent"),
    Verbs("chronyc", "tracking/0 sources/0 sourcestats/0 activity/0", false, "nv", NONE),
    Verbs("zpool", "status list", false, "vHPLTx o:word", NONE),
    Verbs("zfs", "list", false, "rHp d:num o:word s:word S:word t:word", NONE),
    Verbs("bluetoothctl", "show devices list/0", false, NONE, NONE),
    Verbs("ubuntu-drivers", "devices/0 list/0", false, NONE, NONE),
    Verbs("nvme", "list/0", false, "v o:word", "output-format=word verbose"),
];

impl Kind {
    fn of(name: &str) -> Kind {
        match name {
            "text" => Kind::Text,
            "num" => Kind::Num,
            "host" => Kind::Host,
            "pause" => Kind::Pause,
            "look" => Kind::Look,
            "read" => Kind::Read,
            "zipped" => Kind::Zipped,
            "tree" => Kind::Tree,
            "compared" => Kind::Compared,
            "disk" => Kind::Disk,
            "format" => Kind::Format,
            "date" => Kind::Date,
            "filter" => Kind::Filter,
            "module" => Kind::Module,
            "pids" => Kind::Pids,
            "psuser" => Kind::PsUser,
            "pscolumns" => Kind::PsColumns,
            "smartlog" => Kind::SmartLog,
            "match" => Kind::Match,
            "lines" => Kind::Lines,
            _ => Kind::Word,
        }
    }

    /// Whether `value` is of this kind.
    fn check(self, value: &Text) -> Result {
        let unclear =
            || format!("it is not clear from the script what {} is", if self == Kind::Read { "read" } else { "meant" });
        match self {
            Kind::Text => return Ok(()),
            Kind::Read => return check_file(value),
            Kind::Zipped => {
                check_file(value)?;
                let path = value.path().unwrap_or_default();
                return match path == "-" || [".gz", ".z", ".Z"].iter().any(|end| path.ends_with(end)) {
                    true => Ok(()),
                    false => Err(format!("write the whole name of the file, {path}.gz or the like")),
                };
            }
            Kind::Tree | Kind::Compared => {
                let path = value.path().ok_or_else(unclear)?;
                return match self {
                    _ if path == "-" => Ok(()),
                    Kind::Tree => paths::check_read_all(&path),
                    _ => paths::check_compared(&path),
                };
            }
            Kind::Date => {
                // Blanks before the TZ do not count.
                let ok = match value.get() {
                    Some(date) => !date.trim_start().starts_with("TZ"),
                    None => !matches!(value.start().trim_start().chars().next(), None | Some('T')),
                };
                return match ok {
                    true => Ok(()),
                    false => Err("a date must not begin with TZ, nor with what is not known here (write @$x for \
                                  seconds)"
                        .into()),
                };
            }
            Kind::Look => return check_look(value),
            Kind::Match => {
                return match value.get() {
                    Some(s) if s.contains('=') || s.chars().all(|c| c.is_ascii_hexdigit() || "+-".contains(c)) => {
                        Ok(())
                    }
                    _ => check_look(value),
                }
            }
            _ => {}
        }
        let s = value.get().ok_or_else(unclear)?;
        let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        let ok = match self {
            Kind::Num => is_num(s),
            Kind::Pause => s.parse::<f64>().is_ok_and(|n| (0.2..=60.0).contains(&n)),
            Kind::Host => is_host(s),
            Kind::Disk => is_disk(s),
            Kind::Format => s.starts_with('+'),
            Kind::Filter => s.chars().all(|c| c.is_ascii_alphanumeric() || ":./*[]=!<>()-_% ".contains(c)),
            Kind::Module => !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)),
            Kind::Lines => s == "all" || digits(s.strip_prefix('+').unwrap_or(s)),
            Kind::Pids => s.split([',', ' ']).all(digits),
            Kind::PsUser => s.split(',').all(|u| u == "root" || digits(u)),
            Kind::PsColumns => {
                // Such as pid,args:50 or pid= — environ shows secrets.
                let name = |c: &str| {
                    let c = c.split([':', '=']).next().unwrap_or_default();
                    !c.is_empty() && c.chars().all(|c| c.is_ascii_lowercase() || c == '%' || c == '_') && c != "environ"
                };
                s.split([',', ' ']).all(name) && s.chars().all(|c| c.is_ascii_alphanumeric() || "%_:=, ".contains(c))
            }
            Kind::SmartLog => {
                let log = s.split(',').next().unwrap_or_default();
                let logs = "error selftest selective directory background ssd scttemp scttempsts devstat xerror xselftest sasphy sataphy";
                logs.split(' ').any(|l| l == log)
            }
            _ => is_word(s),
        };
        match ok {
            true => Ok(()),
            false => Err(format!("{s:?} is not known to be read-only here")),
        }
    }
}

fn is_word(s: &str) -> bool {
    s.chars().all(|c| c.is_alphanumeric() || "_.:,@%=+-/".contains(c))
}

/// Such as 5, +3, 1.5 or 10M.
fn is_num(s: &str) -> bool {
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let unit = s.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    s.starts_with(|c: char| c.is_ascii_digit()) && unit.len() <= 3 && unit.chars().all(|c| c.is_ascii_alphabetic())
}

fn is_host(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphanumeric() || c == ':')
        && s.chars().all(|c| c.is_alphanumeric() || ".:-_%".contains(c))
}

/// Whether `s` is the file of a disk (or a part of one): opening it does
/// nothing. Opening others does: /dev/watchdog counts down to a restart.
fn is_disk(s: &str) -> bool {
    let Some(name) = s.strip_prefix("/dev/") else { return false };
    let plain = |s: &str| {
        !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
    };
    let known = ["sd", "hd", "vd", "xvd", "nvme", "mmcblk", "loop", "md", "dm-", "sr", "zram", "nbd", "bcache"];
    match name.split_once('/') {
        None => {
            let kind = known.iter().find_map(|k| name.strip_prefix(k));
            // After the kind, a letter or a number: not /dev/sda_x or /dev/nvme-fabrics.
            kind.is_some_and(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric()))
        }
        Some(("mapper", name)) => plain(name) && name != "control",
        Some(("disk", rest)) => rest.split_once('/').is_some_and(|(by, name)| {
            by.starts_with("by-")
                && plain(by)
                && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-\\+".contains(c))
        }),
        _ => false,
    }
}

/// Whether the file that is read is known and may be.
pub(super) fn check_file(file: &Text) -> Result {
    let path = file.path().ok_or("it is not clear from the script what is read (write \"$x\" with quotes)")?;
    if path == "-" {
        return Ok(()); // stdin
    }
    // A + may begin an option of old, and strings reads more options from the
    // file after an @.
    if path.starts_with(['+', '@']) {
        return Err(format!("{path:?} is not known to be read-only here"));
    }
    paths::check_read(&path)
}

fn check_look(path: &Text) -> Result {
    let start = path.start();
    let unclear = || Err("it is not clear from the script what is looked at (write \"$x\" with quotes)".into());
    if start.starts_with('+') {
        return unclear();
    }
    if let Some(path) = path.path() {
        return paths::check_look(&path);
    }
    // Where nothing is known of a path, at least its first folder must be, and
    // no ".." may lead out of it again.
    let up = |p: &Piece| matches!(p, Piece::Known(s) if s.contains(".."));
    if !(start.starts_with('/') && start.trim_start_matches('/').contains('/')) || path.0[1..].iter().any(up) {
        return unclear();
    }
    paths::check_look(&format!("{start}*/*"))
}

/// Whether `name=value` sets a harmless locale.
pub(super) fn check_locale(name: &str, value: &Text) -> Result {
    let names = ["LANG", "LANGUAGE", "LC_ALL", "LC_COLLATE", "LC_CTYPE", "LC_MESSAGES", "LC_NUMERIC", "LC_TIME"];
    match value.get() {
        Some(v) if names.contains(&name) && is_locale(v) => Ok(()),
        _ => Err(format!("setting ${name} to this is not known to be read-only")),
    }
}

/// The options of a command that take none, or one, of the values.
#[derive(Default)]
struct Options {
    /// Letters without a value.
    flags: String,
    /// Letters with one; true: only if it is attached.
    values: Vec<(char, Kind, bool)>,
    /// Whole words after a dash.
    words: Vec<(&'static str, Option<Kind>)>,
    number: bool,
    long: Vec<(&'static str, Option<Kind>, bool)>,
}

impl Options {
    fn new(short: &'static str, long: &'static str) -> Options {
        let mut o = Options::default();
        for mut s in short.split_whitespace() {
            if let Some(word) = s.strip_prefix('-') {
                let (word, kind) = word.split_once(':').map_or((word, None), |(w, k)| (w, Some(Kind::of(k))));
                o.words.push((word, kind));
                continue;
            }
            // "abc:num" is a, b and c with a value.
            if let Some(i) = s.find([':', '?']) {
                let c = s[..i].chars().next_back().unwrap_or(' ');
                o.values.push((c, Kind::of(&s[i + 1..]), s[i..].starts_with('?')));
                s = &s[..i - c.len_utf8()];
            }
            o.number |= s.contains('#');
            o.flags.extend(s.chars().filter(|c| *c != '#'));
        }
        o.long = long
            .split_whitespace()
            .map(|l| match l.find(['=', '?']) {
                Some(i) => (&l[..i], Some(Kind::of(&l[i + 1..])), l[i..].starts_with('?')),
                None => (l, None, true),
            })
            .collect();
        o
    }

    /// Checks the options among `args`.
    fn check<'a>(&self, args: &'a [Arg]) -> Result<Checked<'a>> {
        let (mut rest, mut seen, mut late) = (Vec::new(), Vec::new(), Vec::new());
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg.text.starts_unknown() {
                return Err("an argument that is not known here may be an option (write -- before it)".into());
            }
            let start = arg.text.start();
            if !start.starts_with('-') || arg.text.get() == Some("-") {
                rest.push(arg);
                continue;
            }
            if arg.many {
                return Err(format!("{start:?} may be several options"));
            }
            if arg.text.get() == Some("--") {
                rest.extend(args.by_ref());
                break;
            }
            let first = rest.is_empty();
            let seen = if first { &mut seen } else { &mut late };
            let mut value_of = |name: String, attached: Option<Text>, kind: Kind| -> Result {
                let wrong = |e| format!("{name}: {e}");
                if let Some(value) = attached {
                    return kind.check(&value).map_err(wrong);
                }
                let value = match args.next() {
                    Some(a) if !a.many => &a.text,
                    _ => return Err(format!("{name} needs one value")),
                };
                if !first && matches!(kind, Kind::Text | Kind::Word) {
                    check_file(value).map_err(wrong)?; // it may be one there
                }
                kind.check(value).map_err(wrong)
            };
            // What follows `n` bytes of the known start.
            let after = |n: usize| {
                let mut t = Text::known(&start[n..]);
                arg.text.0[1..].iter().for_each(|p| t.push(p.clone()));
                t
            };
            let unknown = |o: &str| Err(format!("{o} is not known to be read-only"));

            if let Some(long) = start.strip_prefix("--") {
                let name = long.split('=').next().unwrap_or_default();
                let known = self.long.iter().find(|(n, ..)| *n == name);
                let attached = long.contains('=').then(|| after(2 + name.len() + 1));
                match known {
                    _ if attached.is_none() && arg.text.get().is_none() => return unknown(start),
                    Some((_, None, _)) if attached.is_none() => {}
                    Some((_, Some(kind), optional)) => {
                        if attached.is_some() || !optional {
                            value_of(format!("--{name}"), attached, *kind)?;
                        }
                    }
                    _ => return unknown(&format!("--{name}")),
                }
                seen.push(name.to_string());
                continue;
            }
            if let Some((word, kind)) = self.words.iter().find(|(w, _)| arg.text.get() == Some(&format!("-{w}"))) {
                if let Some(kind) = kind {
                    value_of(format!("-{word}"), None, *kind)?;
                }
                seen.push(word.to_string());
                continue;
            }
            let numeric = |s: &str| s.len() > 1 && s[1..].chars().all(|c| c.is_ascii_digit());
            if self.number && arg.text.get().is_some_and(numeric) {
                continue;
            }
            let mut done = false;
            for (i, c) in start.char_indices().skip(1) {
                seen.push(c.to_string());
                if self.flags.contains(c) {
                    continue;
                }
                let Some((_, kind, optional)) = self.values.iter().find(|(v, ..)| *v == c) else {
                    return unknown(&format!("-{c}"));
                };
                let attached = Some(after(i + c.len_utf8())).filter(|t| !t.0.is_empty());
                if attached.is_some() || !optional {
                    value_of(format!("-{c}"), attached, *kind)?;
                }
                done = true;
                break;
            }
            if !done && arg.text.get().is_none() {
                return unknown(start);
            }
        }
        Ok(Checked { rest, seen, late })
    }
}

/// What [`Options::check`] found.
struct Checked<'a> {
    /// The arguments that are no options.
    rest: Vec<&'a Arg>,
    /// The options before the first of these.
    seen: Vec<String>,
    /// Those after it. Most programs obey them just the same, but some
    /// versions take them for arguments. So what a command needs must be in
    /// `seen`, and what makes it do more may be here too.
    late: Vec<String>,
}

/// Checks the arguments that are no options against `kinds` (see [`Row`]).
fn check_rest(rest: &[&Arg], kinds: &str) -> Result {
    let mut rest = rest.iter().peekable();
    for kind in kinds.split_whitespace() {
        let name = kind.trim_end_matches(['*', '+', '?']);
        if kind.ends_with(['*', '+']) {
            if kind.ends_with('+') && rest.peek().is_none() {
                return Err("an argument is missing".into());
            }
            for arg in rest.by_ref() {
                match name {
                    // Only listed for commands that take any.
                    "text" => {}
                    _ => Kind::of(name).check(&arg.text)?,
                }
            }
            continue;
        }
        match rest.next() {
            Some(arg) if arg.many => return Err("it is not clear from the script how many arguments there are".into()),
            Some(arg) => match name {
                "jq" => {
                    // Modules are files; the environment is not worth it.
                    let program = arg.text.get().ok_or("the program for jq is not known here")?;
                    if ["import", "include", "modulemeta", "input_filename", "$__prog_args"].iter().any(|w| program.contains(w)) {
                        return Err("this program for jq is not known to be read-only".into());
                    }
                }
                "rfkill" => one_of(&arg.text, "list")?,
                "snap" => one_of(&arg.text, "list version info changes services connections")?,
                "docker" => one_of(&arg.text, "ps images version info")?,
                _ => Kind::of(name).check(&arg.text)?,
            },
            None if kind.ends_with('?') => {}
            None => return Err("an argument is missing".into()),
        }
    }
    match rest.next() {
        Some(arg) => Err(format!("the argument {:?} is not known to be read-only", arg.text.start())),
        None => Ok(()),
    }
}

fn one_of(value: &Text, words: &str) -> Result {
    match value.get() {
        Some(v) if words.split(' ').any(|w| w == v) => Ok(()),
        _ => Err(format!("{:?} is not known to be read-only", value.start())),
    }
}

/// Whether the command `args` only reads, with the variables `env` set for it.
/// `piped`: its stdin is not empty.
pub(super) fn check(env: &[(&str, Text)], args: &[Arg], piped: bool) -> Result {
    let name = args.first().filter(|a| !a.many).and_then(|a| a.text.get());
    let name = name.ok_or("the script runs a command that is not known here")?;
    for (var, value) in env {
        match *var {
            "IFS" if name == "read" => {}
            "SYSTEMD_PAGER" | "PAGER" if matches!(value.get(), Some("" | "cat")) => {}
            "COLUMNS" if value.get().is_some_and(is_num) => {}
            _ => check_locale(var, value)?,
        }
    }
    run(name, &args[1..], piped).map_err(|e| format!("{name}: {e}"))
}

static TABLE: LazyLock<Vec<(&'static str, Options, &'static Row)>> =
    LazyLock::new(|| ROWS.iter().map(|r| (r.0, Options::new(r.1, r.2), r)).collect());

/// `name` without the folder, if it is one where the system has its programs.
/// Another one may be a user's.
fn without_folder(name: &str) -> &str {
    let folders = ["/usr/bin/", "/bin/", "/usr/sbin/", "/sbin/"];
    folders.iter().find_map(|f| name.strip_prefix(f)).unwrap_or(name)
}

/// What `args` of `name` do.
fn run(name: &str, args: &[Arg], piped: bool) -> Result {
    let whole = name;
    let name = without_folder(name);
    if name != whole && matches!(name, "read" | "command" | "type" | "[[" | "ulimit") {
        return Err("it is not known to be read-only".into());
    }
    if let Some((_, options, Row(_, _, _, kinds, needs))) = TABLE.iter().find(|(n, ..)| *n == name) {
        let Checked { rest, seen, .. } = options.check(args)?;
        let there = |o: &str| seen.iter().any(|s| s == o);
        let ok = match needs.split_once('&') {
            Some((a, b)) => there(a) && there(b),
            None => needs.is_empty() || needs.split(' ').any(there),
        };
        if !ok {
            let needs = needs.replace('&', " and -").replace(' ', " or -").replace(" or -and or ", " and ");
            return Err(format!("without -{needs} it is not known to be read-only"));
        }
        return check_rest(&rest, kinds);
    }
    if let Some(Verbs(_, verbs, alone, short, long)) = VERBS.iter().find(|v| v.0 == name) {
        let rest = Options::new(short, long).check(args)?.rest;
        let Some((verb, more)) = rest.split_first() else {
            return if *alone { Ok(()) } else { Err("without arguments it is not known to be read-only".into()) };
        };
        let word = verb.text.get().filter(|_| !verb.many).ok_or("what it does is not known here")?;
        let known = verbs.split_whitespace().map(|v| v.split_once('/').unwrap_or((v, ""))).find(|(v, _)| *v == word);
        let Some((_, limit)) = known else { return Err(format!("{word:?} is not known to be read-only")) };
        if limit.parse().is_ok_and(|limit: usize| more.len() > limit || more.iter().any(|a| a.many)) {
            return Err(format!("{word:?} with these arguments is not known to be read-only"));
        }
        // Other computers are asked for these.
        if word == "query" {
            return more.iter().try_for_each(|a| Kind::Host.check(&a.text));
        }
        return Ok(());
    }
    match name {
        // Shown as they are.
        "echo" | ":" => Ok(()),
        "exit" | "break" | "continue" if args.len() <= 1 => Ok(()),
        "pwd" => check_rest(&Options::new("LP", NONE).check(args)?.rest, NONE),
        "which" => check_rest(&Options::new("as", "all").check(args)?.rest, "text*"),
        "type" => check_rest(&Options::new("aftpP", NONE).check(args)?.rest, "text*"),
        // Only before the name: another command's options follow it.
        "command" => match args.first().and_then(|a| a.text.get()) {
            Some("-v" | "-V") => Ok(()),
            _ => Err("only with -v is it known to be read-only".into()),
        },
        "read" => read(args),
        "set" => set(args),
        "export" => export(args),
        "printf" => printf(args),
        "[" | "[[" | "test" => test(name, args),
        "grep" | "egrep" | "fgrep" => grep(args),
        "find" => find(args),
        "sed" => sed(args),
        "awk" | "gawk" | "mawk" => awk(args),
        "ps" => ps(args),
        "ip" => ip(args),
        "nmcli" => nmcli(args),
        "iw" => iw(args),
        "getent" => getent(args),
        "sysctl" => sysctl(args),
        "nft" => nft(args),
        "rpm" => rpm(args),
        "dnf" => dnf(args),
        "service" => service(args),
        "pacman" => pacman(args),
        "nslookup" => nslookup(args, piped),
        "dig" => dig(args),
        "sudo" | "timeout" | "nice" => wrapped(name, args, piped),
        "cd" => Err("write whole paths instead".into()),
        "less" | "more" => Err("nobody is there to page; use cat".into()),
        _ => Err("it is not known to be read-only".into()),
    }
}

/// The words of `args`, which all must be known.
fn words(args: &[Arg]) -> Result<Vec<&str>> {
    let words: Option<Vec<&str>> = args.iter().map(|a| if a.many { None } else { a.text.get() }).collect();
    words.ok_or_else(|| "its arguments are not known here".into())
}

/// The commands that run another one, see [`wrapped`].
pub(super) fn is_wrapper(name: &str) -> bool {
    matches!(without_folder(name), "sudo" | "timeout" | "nice")
}

/// Whether `arg` may be an argument of a wrapper's own.
pub(super) fn is_wrappers_own(arg: &str) -> bool {
    arg.starts_with('-') || is_num(arg)
}

/// A command that runs another one.
fn wrapped(name: &str, args: &[Arg], piped: bool) -> Result {
    let mut args = args;
    let mut next = || {
        let (first, rest) = args.split_first()?;
        args = rest;
        first.text.get().filter(|_| !first.many)
    };
    let mut command = next();
    match name {
        "sudo" => {
            if command == Some("-n") {
                command = next();
            }
            // sudo does not pass on where the executor wants temporary files.
            let sort = |a: &Arg| a.text.get().is_some_and(|t| without_folder(t) == "sort");
            if command.is_some_and(|c| without_folder(c) == "sort") || args.iter().any(sort) {
                return Err("run sort without it".into());
            }
        }
        "timeout" => {
            if !command.is_some_and(is_num) {
                return Err("only with a time is it known to be read-only".into());
            }
            command = next();
        }
        _ => {
            if command == Some("-n") {
                if !next().is_some_and(is_num) {
                    return Err("-n needs a number".into());
                }
                command = next();
            }
        }
    }
    let command = command.ok_or("the command it runs is not known here")?;
    // What bash itself does cannot be run so.
    if matches!(
        command,
        "read" | "set" | "export" | "[[" | "command" | "type" | "ulimit" | "exit" | "break" | "continue"
    ) {
        return Err(format!("{command} is no program"));
    }
    run(command, args, piped).map_err(|e| format!("{command}: {e}"))
}

fn read(args: &[Arg]) -> Result {
    let names = Options::new("rs d:text n:num N:num t:num p:text", NONE).check(args)?.rest;
    names.iter().try_for_each(|a| match a.text.get() {
        Some(n) if is_name(n) && (assignable(n) || n == "_") && !a.many => Ok(()),
        _ => Err("the variable it sets is not known here".into()),
    })
}

fn set(args: &[Arg]) -> Result {
    let mut words = words(args)?.into_iter();
    // Without any it shows every variable.
    while let Some(w) = words.next() {
        let letters = w.strip_prefix(['-', '+']).unwrap_or(" ");
        if letters.is_empty()
            || !letters.chars().all(|c| "euxo".contains(c))
            || letters.contains('o') && !letters.ends_with('o')
        {
            return Err(format!("{w:?} is not known to be read-only"));
        }
        if letters.ends_with('o') && !matches!(words.next(), Some("pipefail" | "errexit" | "nounset" | "xtrace")) {
            return Err("this option is not known to be read-only".into());
        }
    }
    Ok(())
}

fn export(args: &[Arg]) -> Result {
    let known = words(args)?;
    if known.is_empty() {
        return Err("it is not known to be read-only".into());
    }
    known.iter().try_for_each(|w| match w.split_once('=') {
        Some(("SYSTEMD_PAGER" | "PAGER", "" | "cat")) => Ok(()),
        Some((name, value)) => check_locale(name, &Text::known(value)),
        None => Err(format!("exporting {w} is not known to be read-only")),
    })
}

/// The format must be known: `%n` assigns to a variable, whose name can run
/// commands.
fn printf(args: &[Arg]) -> Result {
    let (args, plain) = match args.first() {
        Some(a) if a.text.get() == Some("--") => (&args[1..], true),
        _ => (args, false),
    };
    let Some(format) = args.first() else { return Err("a format is missing".into()) };
    let format = format.text.get().filter(|_| !format.many).ok_or("its format is not known here; use '%s'")?;
    if format.starts_with('-') && !plain {
        return Err("options are not known to be read-only".into());
    }
    let mut rest = format;
    while let Some(i) = rest.find('%') {
        rest = rest[i + 1..].trim_start_matches(|c: char| c.is_ascii_digit() || "-+ #.'".contains(c));
        rest = rest.strip_prefix("ll").or(rest.strip_prefix('l')).unwrap_or(rest);
        if let Some(time) = rest.strip_prefix('(') {
            // %(%F %T)T is a time.
            let end = time.find(')').ok_or("this format is not understood")?;
            rest = &time[end + 1..];
            if !rest.starts_with('T') {
                return Err("this format is not understood".into());
            }
        }
        match rest.chars().next() {
            Some(c) if "%diouxXeEfFgGaAcsbqT".contains(c) => rest = &rest[1..],
            _ => return Err("this format is not known to be read-only".into()),
        }
    }
    Ok(())
}

/// The forms of a test in which every operator is written out. (Others can be
/// understood in more than one way, and `-v` can run commands.)
fn test(name: &str, args: &[Arg]) -> Result {
    let end = match name {
        "[" => "]",
        "[[" => "]]",
        _ => "",
    };
    let mut args = args;
    if !end.is_empty() {
        args = match args.split_last() {
            Some((last, args)) if last.text.get() == Some(end) => args,
            _ => return Err(format!("{end:?} is missing")),
        };
    }
    if args.iter().any(|a| a.many) {
        return Err("write its variables in quotes".into());
    }
    while args.len() > 1 && args[0].text.get() == Some("!") {
        args = &args[1..];
    }
    let not_understood = || Err("this test is not understood".into());
    match args {
        [] => Ok(()),
        // Only a text, unless it is a test of its own.
        [_] => Ok(()),
        [op, value] => match op.text.get() {
            Some("-z" | "-n") => Ok(()),
            Some(
                "-e" | "-f" | "-d" | "-r" | "-w" | "-x" | "-s" | "-L" | "-h" | "-b" | "-c" | "-p" | "-S" | "-u" | "-g"
                | "-k",
            ) => check_look(&value.text),
            Some("-t") => Kind::Num.check(&value.text),
            _ => not_understood(),
        },
        [a, op, b] => match op.text.get() {
            Some("=" | "==" | "!=") => Ok(()),
            Some("=~") if name == "[[" => Ok(()),
            // In [[ the numbers may be expressions, which can run commands.
            Some("-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") if name != "[[" => Ok(()),
            Some("-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") => {
                let number =
                    |a: &Arg| a.text.get().is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
                if number(a) && number(b) {
                    Ok(())
                } else {
                    Err("compare numbers with [ ] instead".into())
                }
            }
            _ => not_understood(),
        },
        _ => not_understood(),
    }
}

fn grep(args: &[Arg]) -> Result {
    // Not -R, which follows links, nor -D and -d.
    static GREP: LazyLock<Options> = LazyLock::new(|| {
        Options::new(
            "ivclLnHhoqswxEFGPabzyrT A:num B:num C:num m:num e:text f:read #",
            "ignore-case invert-match count files-with-matches files-without-match line-number with-filename \
             no-filename only-matching quiet silent no-messages word-regexp line-regexp extended-regexp fixed-strings \
             basic-regexp perl-regexp text null null-data recursive initial-tab byte-offset after-context=num \
             before-context=num context=num max-count=num regexp=text file=read include=text exclude=text \
             exclude-dir=text color?word colour?word line-buffered",
        )
    });
    let Checked { rest, seen, late } = GREP.check(args)?;
    let has = |o: &[&str]| seen.iter().chain(&late).any(|s| o.contains(&&**s));
    // With one of these, wherever it is, the first argument is a file too.
    let files = if has(&["e", "f", "regexp", "file"]) {
        &rest[..]
    } else {
        match rest.split_first() {
            Some((pattern, files)) if !pattern.many => files,
            Some(_) => return Err("write its pattern in quotes".into()),
            None => return Err("a pattern is missing".into()),
        }
    };
    if has(&["r", "recursive"]) {
        // Without a folder it reads the current one, which is /.
        return check_rest(files, "tree+");
    }
    check_rest(files, "read*")
}

fn find(args: &[Arg]) -> Result {
    let mut args = args;
    while let [first, rest @ ..] = args {
        if !matches!(first.text.get(), Some("-H" | "-L" | "-P")) {
            break;
        }
        args = rest;
    }
    // The folders to look through.
    while let [first, rest @ ..] = args {
        if first.text.starts_unknown() {
            return Err("a folder that is not known here may be an option".into());
        }
        if first.text.start().starts_with(['-', '(', ')', '!', ',']) {
            break;
        }
        check_look(&first.text)?;
        args = rest;
    }
    if args.iter().any(|a| a.many) {
        return Err("write its patterns in quotes".into());
    }
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let test = arg.text.get().ok_or("an argument that is not known here may be an action")?;
        let kind = match test {
            "(" | ")" | "!" | "," | "-not" | "-a" | "-and" | "-o" | "-or" | "-print" | "-print0" | "-ls" | "-prune"
            | "-quit" | "-true" | "-false" | "-empty" | "-readable" | "-writable" | "-executable" | "-nouser"
            | "-nogroup" | "-mount" | "-xdev" | "-daystart" | "-depth" | "-noleaf" => continue,
            "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-iwholename" | "-regex" | "-iregex"
            | "-lname" | "-ilname" | "-printf" | "-user" | "-group" | "-perm" => Kind::Text,
            "-newermt" => Kind::Date,
            "-type" | "-xtype" | "-size" | "-regextype" | "-fstype" => Kind::Word,
            "-mtime" | "-atime" | "-ctime" | "-mmin" | "-amin" | "-cmin" | "-maxdepth" | "-mindepth" | "-inum"
            | "-links" | "-uid" | "-gid" => Kind::Num,
            "-newer" | "-anewer" | "-cnewer" | "-samefile" => Kind::Look,
            _ => return Err(format!("{test:?} is not known to be read-only")),
        };
        let value = args.next().ok_or_else(|| format!("{test} needs a value"))?;
        kind.check(&value.text).map_err(|e| format!("{test}: {e}"))?;
    }
    Ok(())
}

fn sed(args: &[Arg]) -> Result {
    // Not -i and -f.
    let (mut scripts, mut others) = (Vec::new(), Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let whole = arg.text.get();
        match whole {
            Some("-e" | "--expression") => scripts.push(rest.next().ok_or("-e needs a value")?),
            // Such as -ne.
            Some(w)
                if w.strip_prefix('-')
                    .and_then(|w| w.strip_suffix('e'))
                    .is_some_and(|w| w.chars().all(|c| "nErsuz".contains(c))) =>
            {
                scripts.push(rest.next().ok_or("-e needs a value")?);
                others.push(Arg { text: Text::known(&w[..w.len() - 1]), many: false });
            }
            Some("--") => {
                others.push(arg.clone());
                others.extend(rest.by_ref().cloned());
            }
            _ => others.push(arg.clone()),
        }
    }
    let rest =
        Options::new("nErsuz", "quiet silent regexp-extended separate unbuffered null-data").check(&others)?.rest;
    let mut files = &rest[..];
    if scripts.is_empty() {
        let (first, others) = rest.split_first().ok_or("a script is missing")?;
        scripts.push(first);
        files = others;
    }
    for script in scripts {
        let script = script.text.get().filter(|_| !script.many).ok_or("its script is not known here")?;
        sed_only_edits(script)?;
    }
    check_rest(files, "read*")
}

fn awk(args: &[Arg]) -> Result {
    let mut args = args.iter();
    let program = loop {
        let arg = args.next().ok_or("a program is missing")?;
        let start = arg.text.start();
        if arg.text.starts_unknown() || arg.many {
            return Err("its program is not known here".into());
        }
        let value = match start {
            _ if !start.starts_with('-') => break arg,
            "--" if arg.text.get().is_some() => break args.next().filter(|a| !a.many).ok_or("a program is missing")?,
            "-F" | "-v" if arg.text.get().is_some() => {
                args.next().filter(|a| !a.many).ok_or("a value is missing")?.text.start()
            }
            _ if start.starts_with("-F") => continue,
            _ if start.starts_with("-v") => &start[2..],
            _ => return Err(format!("{start} is not known to be read-only")),
        };
        if start.starts_with("-v") {
            // Its own variables have small letters.
            let (name, _) = value.split_once('=').ok_or("the variable it sets is not known here")?;
            let own = ["FS", "OFS", "RS", "ORS", "SUBSEP", "OFMT", "CONVFMT", "IGNORECASE"].contains(&name);
            if !(is_name(name) && (own || name.contains(|c: char| c.is_ascii_lowercase()))) {
                return Err(format!("setting {name} is not known to be read-only"));
            }
        }
    };
    let program = program.text.get().ok_or("its program is not known here (give it values with -v)")?;
    awk_only_computes(program)?;
    let files: Vec<&Arg> = args.collect();
    // Or an assignment.
    if files.iter().any(|f| {
        f.text.start().contains('=')
            || f.text.starts_unknown()
            || f.text.start().starts_with('-') && f.text.get() != Some("-")
    }) {
        return Err("its arguments are not known to be files".into());
    }
    check_rest(&files, "read*")
}

/// What ps understands in the old way of BSD shows the environment of every
/// process with the letter e, and it reads options that do not go together
/// (`-ef -T`) in this way. So only one word with such letters is accepted, and
/// only of those that were tried out with everything else here.
fn ps(args: &[Arg]) -> Result {
    let mut rest = args.iter();
    let mut letters = 0;
    while let Some(arg) = rest.next() {
        let mut value = |attached: &str, kind: Kind| {
            if !attached.is_empty() {
                return kind.check(&Text::known(attached));
            }
            match rest.next() {
                Some(a) if !a.many => kind.check(&a.text),
                _ => Err("a value is missing".into()),
            }
        };
        let word = arg.text.get().filter(|_| !arg.many).ok_or("its arguments are not known here")?;
        if let Some(long) = word.strip_prefix("--") {
            let (name, attached) = long.split_once('=').unwrap_or((long, ""));
            if attached.is_empty() && long.contains('=') {
                return Err("a value is missing".into());
            }
            match name {
                "no-headers" | "no-heading" | "noheaders" | "forest" | "headers" if attached.is_empty() => {}
                "sort" => {
                    let columns = attached.replace(['-', '+'], "");
                    value(&columns, Kind::PsColumns)?;
                }
                "pid" | "ppid" => value(attached, Kind::Pids)?,
                "user" => value(attached, Kind::PsUser)?,
                _ => return Err(format!("--{name} is not known to be read-only")),
            }
        } else if let Some(options) = word.strip_prefix('-') {
            // What -aux means depends on whether there is a user x.
            let old_way = options.strip_prefix("aux").is_some_and(|w| w.chars().all(|c| c == 'w'));
            let (flags, last) = match options.char_indices().find(|(_, c)| "oOpuUgGC".contains(*c)) {
                Some((i, c)) if !old_way => (&options[..i], Some((c, &options[i + 1..]))),
                _ => (options, None),
            };
            let known = [
                "", "e", "A", "ef", "eF", "el", "elf", "efl", "ely", "eH", "efH", "ew", "eww", "efw", "efww", "eL",
                "eLf", "efL", "f", "F", "l", "w", "ww", "a", "d", "L", "Lf", "fL", "fw", "fww", "lf", "fl",
            ];
            if !old_way && !(known.contains(&flags) && !(flags.is_empty() && last.is_none())) {
                return Err(format!("-{flags} is not known to be read-only"));
            }
            letters += usize::from(!flags.is_empty());
            match last {
                Some(('o' | 'O', attached)) => value(attached, Kind::PsColumns)?,
                Some(('p', attached)) => value(attached, Kind::Pids)?,
                Some(('C', attached)) => value(attached, Kind::Module)?,
                Some((_, attached)) => value(attached, Kind::PsUser)?,
                None => {}
            }
        } else {
            let (flags, columns) = word.split_once('o').map_or((word, None), |(f, c)| (f, Some(c)));
            if word.is_empty() || !flags.chars().all(|c| "auxwfjlmsvrTh".contains(c)) {
                return Err(format!("{word:?} is not known to be read-only"));
            }
            letters += 1;
            if let Some(columns) = columns {
                value(columns, Kind::PsColumns)?;
            }
        }
    }
    match letters {
        0 | 1 => Ok(()),
        _ => Err("write its letters in one word to have it known as read-only".into()),
    }
}

fn ip(args: &[Arg]) -> Result {
    let mut args = args.iter();
    let mut next = || match args.next() {
        Some(a) if !a.many => a.text.get().map(Some).ok_or("its arguments are not known here"),
        Some(_) => Err("its arguments are not known here"),
        None => Ok(None),
    };
    let object = loop {
        let Some(w) = next()? else { return Ok(()) };
        // Not -b, -n, -a and -all, nor a shortened one.
        let known = [
            "-4",
            "-6",
            "-0",
            "-s",
            "-d",
            "-h",
            "-o",
            "-c",
            "-j",
            "-p",
            "-r",
            "-t",
            "-N",
            "-br",
            "-brief",
            "-color",
            "-color=never",
            "-c=never",
            "-json",
            "-oneline",
            "-pretty",
            "-stats",
            "-statistics",
            "-details",
            "-human",
            "-V",
        ];
        match w {
            "-f" | "-family" if matches!(next()?, Some("inet" | "inet6" | "link")) => {}
            _ if known.contains(&w) => {}
            _ if w.starts_with('-') => return Err(format!("{w} is not known to be read-only")),
            _ => break w,
        }
    };
    let verb = next()?.unwrap_or("show");
    // What to show follows, which changes nothing.
    let shows = matches!(verb, "show" | "list" | "ls" | "lst" | "sh");
    let known = match object {
        // For others "s" is set.
        "a" | "addr" | "address" if verb == "s" => true,
        "a" | "addr" | "address" | "l" | "link" | "ru" | "rule" | "n" | "neigh" | "neighbor" | "neighbour"
        | "maddr" | "maddress" | "mroute" | "tunnel" | "netns" | "netconf" | "token" => shows,
        "r" | "ro" | "route" => shows || verb == "get",
        _ => false,
    };
    match known {
        true => Ok(()),
        false => Err(format!("\"{object} {verb}\" is not known to be read-only")),
    }
}

/// Its forms that show something. Not with -s, which shows passwords.
fn nmcli(args: &[Arg]) -> Result {
    let Checked { rest, seen, .. } =
        Options::new("tpf:word g:word", "terse pretty fields=word get-values=word active colors=word").check(args)?;
    let rest: Vec<Arg> = rest.into_iter().cloned().collect();
    let words = words(&rest)?;
    let known = match words[..] {
        [] => true,
        [o @ ("general" | "gen" | "g" | "device" | "dev" | "d" | "connection" | "con" | "c" | "radio" | "r"
        | "networking"), ref more @ ..] => {
            matches!(
                (o, more),
                (_, [])
                    | ("general" | "gen" | "g", ["status" | "hostname" | "permissions" | "logging"])
                    | ("device" | "dev" | "d", ["status"] | ["show"] | ["show", _] | ["wifi"] | ["wifi", "list"])
                    | ("connection" | "con" | "c", ["show"] | ["show", _])
                    | ("radio" | "r", ["all" | "wifi" | "wwan"])
                    | ("networking", ["connectivity"])
            )
        }
        _ => false,
    };
    // An option after a verb is the verb's: only --active has a place there.
    let global = args.iter().take_while(|a| a.text.start().starts_with('-')).count();
    let after = |a: &Arg| a.text.start().starts_with('-') && a.text.get() != Some("--active");
    let values = seen.iter().filter(|s| matches!(&***s, "f" | "g" | "fields" | "get-values" | "colors")).count();
    if !known || args[global..].iter().skip(values).any(after) {
        return Err("this is not known to be read-only".into());
    }
    Ok(())
}

fn iw(args: &[Arg]) -> Result {
    match words(args)?[..] {
        ["dev" | "phy" | "list"] | ["reg", "get"] | ["dev", _, "info" | "link"] | ["dev", _, "station", "dump"] => {
            Ok(())
        }
        _ => Err("this is not known to be read-only".into()),
    }
}

fn getent(args: &[Arg]) -> Result {
    match words(args)?.split_first() {
        // Not shadow and gshadow. Names of computers are looked up.
        Some((&("passwd" | "group" | "services" | "protocols" | "networks"), _)) => Ok(()),
        Some((&("hosts" | "ahosts" | "ahostsv4" | "ahostsv6"), hosts)) if hosts.iter().all(|h| is_host(h)) => Ok(()),
        _ => Err("this is not known to be read-only".into()),
    }
}

/// Not -w and -p, nor NAME=VALUE.
fn sysctl(args: &[Arg]) -> Result {
    let rest = Options::new("anNebAX r:word", "all names values ignore pattern=word").check(args)?.rest;
    rest.iter().try_for_each(|a| match a.text.get() {
        Some(n) if !a.many && n.chars().all(|c| c.is_ascii_alphanumeric() || "_.-/".contains(c)) => Ok(()),
        _ => Err("only plain names are known to be read-only".into()),
    })
}

/// All arguments are one text to it, in which `;` begins another command.
fn nft(args: &[Arg]) -> Result {
    let rest = Options::new("ajnsy", "handle json numeric stateless terse").check(args)?.rest;
    let rest: Vec<Arg> = rest.into_iter().cloned().collect();
    let words = words(&rest)?;
    let plain = |w: &&str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
    match words.first() == Some(&"list") && words.iter().all(plain) {
        true => Ok(()),
        false => Err("only \"list\" is known to be read-only".into()),
    }
}

/// Only queries, which are those that begin with -q. Not -p, a file or address.
fn rpm(args: &[Arg]) -> Result {
    let words = words(args)?;
    let mut words = words.into_iter();
    let query = |w: &str| w.strip_prefix("-q").is_some_and(|w| w.chars().all(|c| "ailcdRfv".contains(c)));
    if !words.next().is_some_and(query) {
        return Err("only with -q first is it known to be read-only".into());
    }
    while let Some(w) = words.next() {
        let mut value = w;
        if w.starts_with('-') {
            let (name, attached) = w.split_once('=').unwrap_or((w, ""));
            match name {
                "--last" | "--changelog" | "--requires" | "--provides" | "--info" | "--list" | "--scripts"
                | "--all" => continue,
                "--qf" | "--queryformat" | "--whatprovides" | "--whatrequires" => {}
                _ if query(&w.replacen('-', "-q", 1)) => continue,
                _ => return Err(format!("{w} is not known to be read-only")),
            }
            value = if attached.is_empty() { words.next().unwrap_or_default() } else { attached };
            if name.starts_with("--q") && !value.contains("%(") && !value.contains("%{lua") {
                continue;
            }
        }
        paths::check_look(value)?;
        if value.contains(['%', '(', ')']) || value.contains("://") {
            return Err(format!("{value:?} is not known to be read-only"));
        }
    }
    Ok(())
}

/// Only the list of what is installed: others load that of what there is.
fn dnf(args: &[Arg]) -> Result {
    match words(args)?[..] {
        ["list", "installed" | "--installed", ref names @ ..] if names.iter().all(|n| !n.starts_with('-')) => Ok(()),
        _ => Err("only \"list installed\" is known to be read-only".into()),
    }
}

/// The name says which of the system's own scripts runs.
fn service(args: &[Arg]) -> Result {
    let plain = |n: &str| {
        n.starts_with(|c: char| c.is_ascii_alphanumeric())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || "_-.@".contains(c))
    };
    match words(args)?[..] {
        [name, "status"] if plain(name) => Ok(()),
        _ => Err("only \"NAME status\" is known to be read-only".into()),
    }
}

fn pacman(args: &[Arg]) -> Result {
    let words = words(args)?;
    let query = |w: &str| w.strip_prefix("-Q").is_some_and(|w| w.chars().all(|c| "cdeghiklmnoqstu".contains(c)));
    match words.split_first() {
        Some((first, rest))
            if (query(first) || matches!(*first, "-Ss" | "-Si" | "-Sl" | "-Sg"))
                && !rest.iter().any(|w| w.starts_with('-')) =>
        {
            Ok(())
        }
        _ => Err("this is not known to be read-only".into()),
    }
}

/// Without a name it reads commands from stdin.
fn nslookup(args: &[Arg], piped: bool) -> Result {
    let words = words(args)?;
    let (options, hosts): (Vec<&str>, Vec<&str>) = words.into_iter().partition(|w| w.starts_with('-'));
    let option =
        |o: &&str| ["-type=", "-query=", "-timeout=", "-q="].iter().any(|p| o.strip_prefix(p).is_some_and(is_word));
    if piped || hosts.is_empty() || hosts.len() > 2 || !hosts.iter().all(|h| is_host(h)) || !options.iter().all(option)
    {
        return Err("this is not known to be read-only".into());
    }
    Ok(())
}

/// Not -f, a file with more of these, nor -k and -y, keys.
fn dig(args: &[Arg]) -> Result {
    let words = words(args)?;
    let mut words = words.into_iter();
    while let Some(w) = words.next() {
        let host = w.strip_prefix('@').unwrap_or(w);
        let ok = match w {
            "-4" | "-6" => true,
            "-x" => words.next().is_some_and(is_host),
            "-t" => words.next().is_some_and(is_word),
            _ => is_host(host) || w.strip_prefix('+').is_some_and(|o| is_word(o) && !o.contains('/')),
        };
        if !ok {
            return Err(format!("{w:?} is not known to be read-only"));
        }
    }
    Ok(())
}

/// Whether nothing in it is unknown; for the tests.
#[cfg(test)]
pub(super) fn tables_are_sound() {
    for (name, options, row) in TABLE.iter() {
        assert_eq!(TABLE.iter().filter(|(n, ..)| n == name).count(), 1, "{name}");
        let mut letters: Vec<char> = options.flags.chars().chain(options.values.iter().map(|v| v.0)).collect();
        let all = letters.len();
        letters.sort_unstable();
        letters.dedup();
        assert_eq!(letters.len(), all, "{name}: a letter is there twice");
        for need in row.4.split([' ', '&']).filter(|n| !n.is_empty()) {
            let known = letters.iter().any(|l| need == l.to_string()) || options.long.iter().any(|l| l.0 == need);
            assert!(known, "{name}: {need}");
        }
    }
}
