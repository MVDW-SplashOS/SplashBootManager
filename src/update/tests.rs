use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

const SUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("sbm-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.0.join(rel)).unwrap_or_default()
    }

    fn has(&self, rel: &str) -> bool {
        self.0.join(rel).exists()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Scripted tools: answers by command-line prefix (first match wins),
/// unsquashfs writes `image_tree` into its -d directory.
struct Fake {
    answers: RefCell<Vec<(String, Result<String, String>)>>,
    calls: RefCell<Vec<String>>,
    image_tree: Vec<(String, String)>,
    unsquash: Result<(), String>,
}

impl Fake {
    fn new() -> Fake {
        Fake { answers: RefCell::new(Vec::new()), calls: RefCell::new(Vec::new()), image_tree: Vec::new(), unsquash: Ok(()) }
    }

    fn on(&self, prefix: &str, out: Result<&str, &str>) {
        self.answers.borrow_mut().push((prefix.into(), out.map(String::from).map_err(String::from)));
    }

    fn ran(&self, prefix: &str) -> bool {
        self.calls.borrow().iter().any(|c| c.starts_with(prefix))
    }
}

impl Run for Fake {
    fn run(&self, cmd: &str, args: &[&str]) -> Result<String, String> {
        let line = std::iter::once(cmd).chain(args.iter().copied()).collect::<Vec<_>>().join(" ");
        self.calls.borrow_mut().push(line.clone());
        let answers = self.answers.borrow();
        match answers.iter().find(|(p, _)| line.starts_with(p.as_str())) {
            Some((_, o)) => o.clone(),
            // the patch's reflink copy really copies
            None if cmd == "cp" => {
                let ok = std::process::Command::new(cmd).args(args).status().map(|s| s.success()).unwrap_or(false);
                if ok { Ok(String::new()) } else { Err("cp failed".into()) }
            }
            None => Ok(String::new()),
        }
    }

    fn stream(&self, cmd: &str, args: &[&str], line: &mut dyn FnMut(&str)) -> Result<(), String> {
        self.run(cmd, args)?;
        let dest = args.iter().position(|a| *a == "-d").map(|i| PathBuf::from(args[i + 1])).unwrap();
        for (rel, text) in &self.image_tree {
            let p = dest.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        for l in ["0%", "garbage", "50%", "100%"] {
            line(l);
        }
        self.unsquash.clone()
    }
}

fn image_tree() -> Vec<(String, String)> {
    [
        ("etc/os-release", "NAME=\"SplashOS\"\nVERSION_ID=\"0.0.2\"\nPRETTY_NAME=\"SplashOS 0.0.2 (Kokomi)\"\n"),
        ("etc/machine-id", "buildmachine\n"),
        ("boot/vmlinuz-7.2.0-splashos", "new kernel"),
        ("boot/initramfs-7.2.0.img", "new initrd"),
        ("boot/grub/grub.cfg", "menuentry \"SplashOS\" {\n    linux /boot/vmlinuz-7.2.0-splashos root=UUID=build ro quiet splashos.bootlogo newflag\n}\n"),
        ("lib/modules/7.2.0/modules.dep", ""),
        ("usr/bin/new-tool", "new"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

fn pending_text(image_uuid: &str) -> String {
    format!(
        "# queued by splash-update\nversion=0.0.2\nname=SplashOS 0.0.2 (Kokomi)\nimage_uuid={image_uuid}\nimage_fstype=bcachefs\nimage_path=/lib/splashos/updates/u.sqfs\nsha256={}\nsize=10\n",
        SUM.to_uppercase()
    )
}

/// boot tree (installed by splashos-install) + old root + data partition
fn setup(t: &Tmp) {
    t.write("boot/loader/loader.conf", "# written by splashos-install\ntimeout 3\ndefault splashos-0.0.1*\n");
    t.write(
        "boot/loader/entries/splashos-0.0.1.conf",
        "title   SplashOS 0.0.1\nlinux   /splashos/7.1.8/linux\ninitrd  /splashos/7.1.8/initrd\noptions root=UUID=rootuuid ro rootfstype=bcachefs quiet\n",
    );
    t.write("boot/loader/entries/splashos-debug-0.0.1.conf", "title   SplashOS 0.0.1 (debug)\noptions root=UUID=rootuuid\n");
    t.write("boot/loader/entries/rescue.conf", "title   Rescue shell\n");
    t.write("boot/splashos/7.1.8/linux", "old kernel");
    t.write("boot/splashos/7.1.8/initrd", "old initrd");
    t.write("boot/splashos/update/pending", &pending_text("datauuid"));
    t.write("work/root/etc/machine-id", "thismachine\n");
    t.write("work/root/usr/bin/old-tool", "old");
    t.write("work/root/lost+found/x", "");
    t.write("work/store/lib/splashos/updates/u.sqfs", "image");
}

fn fake(t: &Tmp) -> Fake {
    let mut f = Fake::new();
    f.image_tree = image_tree();
    let boot = t.0.join("boot").to_string_lossy().into_owned();
    f.on(&format!("findmnt -nro TARGET -T {boot}"), Ok("/"));
    f.on(&format!("findmnt -nro OPTIONS -T {boot}"), Ok("ro,relatime"));
    f.on(&format!("findmnt -nro SOURCE -T {boot}"), Ok("/dev/vda2"));
    f.on("blkid -U rootuuid", Ok("/dev/vda3"));
    f.on("blkid -U datauuid", Ok("/dev/vda5"));
    f.on("sha256sum", Ok(&format!("{SUM}  /x/u.sqfs")));
    f
}

fn apply(t: &Tmp, f: &Fake) -> (Result<String, String>, Vec<(f64, String)>) {
    let mut seen = Vec::new();
    let mut progress = |x: f64, s: &str| seen.push((x, s.to_string()));
    let r = Applier::new(&t.0.join("boot"), &t.0.join("work"), f, &mut progress).apply();
    (r, seen)
}

#[test]
fn applies_a_queued_update() {
    let t = Tmp::new("ok");
    setup(&t);
    let f = fake(&t);
    let (r, seen) = apply(&t, &f);
    assert_eq!(r, Ok("0.0.2".into()));

    // the new root, with this machine's identity, the old one gone
    assert_eq!(t.read("work/root/usr/bin/new-tool"), "new");
    assert!(!t.has("work/root/usr/bin/old-tool"));
    assert!(t.has("work/root/lost+found/x"), "lost+found stays");
    assert_eq!(t.read("work/root/etc/machine-id"), "thismachine\n");
    for leftover in [NEW, OLD, STATE] {
        assert!(!t.has(&format!("work/root/{leftover}")), "{leftover} left behind");
    }
    assert!(t.read("work/root/boot/grub/grub.cfg").contains("linux /boot/vmlinuz-7.2.0-splashos root=UUID=rootuuid ro quiet splashos.bootlogo newflag rootfstype=bcachefs"));

    // kernel + entries
    assert_eq!(t.read("boot/splashos/7.2.0/linux"), "new kernel");
    assert_eq!(t.read("boot/splashos/7.2.0/initrd"), "new initrd");
    assert!(!t.has("boot/splashos/7.1.8"));
    let entry = t.read("boot/loader/entries/splashos-0.0.2.conf");
    assert!(entry.starts_with("title   SplashOS 0.0.2 (Kokomi)\nlinux   /splashos/7.2.0/linux\ninitrd  /splashos/7.2.0/initrd\n"), "{entry}");
    assert!(entry.contains("options root=UUID=rootuuid ro quiet splashos.bootlogo newflag rootfstype=bcachefs\n"), "{entry}");
    let debug = t.read("boot/loader/entries/splashos-debug-0.0.2.conf");
    assert!(debug.contains("(debug)") && debug.contains("systemd.debug-shell=1") && !debug.contains("quiet"));
    assert!(!t.has("boot/loader/entries/splashos-0.0.1.conf") && !t.has("boot/loader/entries/splashos-debug-0.0.1.conf"));
    assert!(t.has("boot/loader/entries/rescue.conf"));
    assert_eq!(t.read("boot/loader/loader.conf"), "# written by splashos-install\ntimeout 3\ndefault splashos-0.0.2*\n");

    // queue consumed, image removed, result written
    assert!(!t.has("boot/splashos/update/pending"));
    assert!(!t.has("work/store/lib/splashos/updates/u.sqfs"));
    assert_eq!(t.read("boot/splashos/update/result"), "status=ok\nversion=0.0.2\nmessage=Updated to SplashOS 0.0.2 (Kokomi)\n");

    // tools: boot partition remounted rw and back, module, mounts undone
    assert!(f.ran("mount -o remount,rw /"));
    assert!(f.ran("modprobe bcachefs"));
    assert!(f.ran("mount -o rw -t bcachefs /dev/vda3"));
    assert!(f.ran("mount -o rw -t bcachefs /dev/vda5"));
    let calls = f.calls.borrow();
    let tail: Vec<&str> = calls.iter().rev().take(4).map(String::as_str).collect();
    assert!(tail[0] == "sync" && tail[1] == "mount -o remount,ro /" && tail[2].starts_with("umount") && tail[3].starts_with("umount"), "{tail:?}");

    // progress: monotonic, from 0 to 1, unpacking spread in between
    assert_eq!(seen.first().unwrap().0, 0.0);
    assert_eq!(seen.last().unwrap(), &(1.0, "SplashOS 0.0.2 (Kokomi) is installed".to_string()));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
    assert!(seen.iter().any(|(x, s)| (*x - 0.45).abs() < 1e-9 && s == "Unpacking the update"));
}

#[test]
fn image_on_the_boot_partition_and_partuuid_root() {
    let t = Tmp::new("bootstore");
    setup(&t);
    // root by PARTUUID, no rootfstype (btrfs is built in), loader.conf
    // default pointing nowhere: the first SplashOS entry is used
    t.write("boot/loader/loader.conf", "default other*\n");
    t.write("boot/loader/entries/splashos-0.0.1.conf", "options root=PARTUUID=pu ro\n");
    t.write("boot/splashos/update/pending", &pending_text("bootuuid").replace("bcachefs", "ext4"));
    t.write("boot/lib/splashos/updates/u.sqfs", "image");
    let _ = std::fs::remove_file(t.0.join("boot/loader/entries/splashos-debug-0.0.1.conf"));
    let mut f = fake(&t);
    f.image_tree.retain(|(p, _)| p != "boot/grub/grub.cfg" && p != "etc/os-release");
    f.image_tree.push(("usr/etc/os-release".into(), String::new()));
    f.image_tree.push(("etc/os-release".into(), String::new()));
    f.on("blkid -U bootuuid", Ok("/dev/vda2"));
    f.on("blkid -o device -t PARTUUID=pu", Ok("/dev/vda3\n"));
    let boot = t.0.join("boot").to_string_lossy().into_owned();
    // the boot fs is mounted read-write at the boot dir itself here
    f.answers.borrow_mut().retain(|(p, _)| !p.starts_with("findmnt -nro TARGET") && !p.starts_with("findmnt -nro OPTIONS"));
    f.on(&format!("findmnt -nro TARGET -T {boot}"), Ok(&boot));
    f.on(&format!("findmnt -nro OPTIONS -T {boot}"), Ok("rw"));
    let (r, _) = apply(&t, &f);
    assert_eq!(r, Ok("0.0.2".into()));
    assert!(!f.ran("modprobe"), "no bcachefs anywhere");
    assert!(!f.ran("mount -o remount"), "already writable");
    assert!(f.ran("mount -o rw /dev/vda3"), "no -t without rootfstype");
    assert!(!t.has("boot/lib/splashos/updates/u.sqfs"));
    // no grub.cfg / PRETTY_NAME in the image: the old entry's options, the queue's name and version
    let entry = t.read("boot/loader/entries/splashos-0.0.2.conf");
    assert!(entry.starts_with("title   SplashOS 0.0.2 (Kokomi)\n"), "{entry}");
    assert!(entry.contains("options root=PARTUUID=pu ro\n"), "{entry}");
    assert!(t.read("boot/loader/loader.conf").ends_with("default splashos-0.0.2*\n"));
}

#[test]
fn resumes_an_interrupted_swap() {
    let t = Tmp::new("resume");
    setup(&t);
    // the machine went down while the new entries were moving in
    t.write(&format!("work/root/{STATE}"), "new");
    t.write(&format!("work/root/{OLD}/usr/bin/old-tool"), "old");
    std::fs::remove_dir_all(t.0.join("work/root/usr")).unwrap();
    std::fs::remove_file(t.0.join("work/root/etc/machine-id")).unwrap();
    for (rel, text) in image_tree() {
        let dest = if rel.starts_with("etc/") { format!("work/root/{rel}") } else { format!("work/root/{NEW}/{rel}") };
        t.write(&dest, &text);
    }
    let f = fake(&t);
    let (r, _) = apply(&t, &f);
    assert_eq!(r, Ok("0.0.2".into()));
    assert!(!f.ran("sha256sum") && !f.ran("unsquashfs"), "no second unpack");
    assert_eq!(t.read("work/root/usr/bin/new-tool"), "new");
    assert!(!t.has(&format!("work/root/{NEW}")) && !t.has(&format!("work/root/{OLD}")) && !t.has(&format!("work/root/{STATE}")));
    assert_eq!(t.read("boot/splashos/7.2.0/linux"), "new kernel");
}

#[test]
fn failures_keep_the_old_system_and_drop_the_queue() {
    type Break = fn(&Tmp, &mut Fake);
    let cases: Vec<(&str, Break, &str)> = vec![
        ("readonly", |_, f| f.on("mount -o remount,rw", Err("mount: permission denied")), "could not make the boot partition writable: mount: permission denied"),
        ("noentry", |t, _| std::fs::remove_dir_all(t.0.join("boot/loader/entries")).unwrap(), "the boot manager has no SplashOS entry"),
        ("noentry2", |t, _| {
            std::fs::remove_dir_all(t.0.join("boot/loader/entries")).unwrap();
            std::fs::create_dir_all(t.0.join("boot/loader/entries")).unwrap();
        }, "the boot manager has no SplashOS entry"),
        ("noroot", |t, _| t.write("boot/loader/entries/splashos-0.0.1.conf", "options ro\n"), "splashos-0.0.1.conf has no root="),
        ("nodev", |_, f| f.answers.borrow_mut().insert(0, ("blkid -U rootuuid".into(), Ok("".into()))), "no device for UUID=rootuuid"),
        ("rootmount", |_, f| f.answers.borrow_mut().insert(0, ("mount -o rw -t bcachefs /dev/vda3".into(), Err("mount: bad superblock".into()))), "could not mount the SplashOS partition: mount: bad superblock"),
        ("nostore", |_, f| f.answers.borrow_mut().insert(0, ("blkid -U datauuid".into(), Err("".into()))), "the partition holding the update is missing"),
        ("storemount", |_, f| f.answers.borrow_mut().insert(0, ("mount -o rw -t bcachefs /dev/vda5".into(), Err("mount: no".into()))), "could not mount the partition holding the update: mount: no"),
        ("noimage", |t, _| std::fs::remove_file(t.0.join("work/store/lib/splashos/updates/u.sqfs")).unwrap(), "the update image is missing (lib/splashos/updates/u.sqfs)"),
        ("unreadable", |_, f| f.answers.borrow_mut().insert(0, ("sha256sum".into(), Err("sha256sum: I/O error".into()))), "could not read the update: sha256sum: I/O error"),
        ("checksum", |_, f| f.answers.borrow_mut().insert(0, ("sha256sum".into(), Ok("ffff  x".into()))), "the update is damaged (checksum mismatch)"),
        ("unsquash", |_, f| f.unsquash = Err("unsquashfs: write failed".into()), "could not unpack the update: unsquashfs: write failed"),
        ("notsplash", |_, f| f.image_tree.retain(|(p, _)| !p.starts_with("lib/")), "the update is not a SplashOS image (no /lib/modules)"),
        ("incomplete", |t, _| t.write("boot/splashos/update/pending", "version=1\n"), "the queued update is incomplete"),
    ];
    for (name, brk, want) in cases {
        let t = Tmp::new(name);
        setup(&t);
        let mut f = fake(&t);
        brk(&t, &mut f);
        let (r, _) = apply(&t, &f);
        assert_eq!(r, Err(want.to_string()), "{name}");
        assert!(!t.has("boot/splashos/update/pending"), "{name}: queue dropped");
        let result = t.read("boot/splashos/update/result");
        assert!(result.starts_with("status=failed\n"), "{name}: {result}");
        assert!(result.ends_with(&format!("message={want}\n")), "{name}: {result}");
        if name != "incomplete" {
            assert!(result.contains("version=0.0.2\n"), "{name}: {result}");
        }
        // the old system is untouched
        if t.has("work/root/usr/bin/old-tool") || name == "nodev" || name == "rootmount" {
            assert!(t.has("boot/splashos/7.1.8/linux"), "{name}");
        }
        assert!(!t.has("work/root/usr/bin/new-tool"), "{name}");
    }
}

#[test]
fn nothing_queued() {
    let t = Tmp::new("none");
    let f = Fake::new();
    let (r, seen) = apply(&t, &f);
    assert_eq!(r, Err("no update is queued".into()));
    assert!(seen.is_empty() && f.calls.borrow().is_empty());
}

#[test]
fn kernel_install_failures() {
    let t = Tmp::new("kfail");
    setup(&t);
    let mut f = fake(&t);
    f.image_tree.retain(|(p, _)| !p.starts_with("boot/initramfs"));
    let (r, _) = apply(&t, &f);
    assert_eq!(r, Err("the update has no kernel/initramfs in /boot".into()));
}

#[test]
fn queue_parsing() {
    let p = Pending::parse(&pending_text("u")).unwrap();
    assert_eq!(
        p,
        Pending {
            version: "0.0.2".into(),
            name: "SplashOS 0.0.2 (Kokomi)".into(),
            image_uuid: "u".into(),
            image_fstype: "bcachefs".into(),
            image_path: "lib/splashos/updates/u.sqfs".into(),
            sha256: SUM.into(),
            size: 10,
            from: None,
        }
    );
    let patch = Pending::parse(&format!("{}kind=patch\nfrom=0.0.1\n", pending_text("u"))).unwrap();
    assert_eq!(patch.from.as_deref(), Some("0.0.1"));
    assert_eq!(p.title(), "SplashOS 0.0.2 (Kokomi)");
    assert_eq!(Pending { version: "1".into(), ..Default::default() }.title(), "SplashOS 1");
    assert!(Pending::parse("version=1\nimage_uuid=u\nimage_path=p\nsha256=short\n").is_none());
    assert!(Pending::parse("").is_none());
    let kv: HashMap<_, _> = parse_kv(" a = 1 \n#c\n\nb=x=y\nnoeq\n").into_iter().collect();
    assert_eq!(kv.len(), 2);
    assert_eq!(kv["a"], "1");
    assert_eq!(kv["b"], "x=y");
}

#[test]
fn cmdline_helpers() {
    assert_eq!(set_param("ro quiet", "root", "UUID=x"), "root=UUID=x ro quiet");
    assert_eq!(set_param("root=a ro", "root", "b"), "root=b ro");
    assert_eq!(set_param("ro", "rootfstype", "btrfs"), "ro rootfstype=btrfs");
    assert_eq!(get_param("root=UUID=a ro x=", "root"), Some("UUID=a"));
    assert_eq!(get_param("root=UUID=a ro x=", "x"), Some(""));
    assert_eq!(get_param("rootwait", "root"), None);
    assert_eq!(debug_opts("ro quiet loglevel=3 splashos.bootlogo vt.global_cursor_default=0 x"), "ro x systemd.show_status=1 systemd.debug-shell=1");
    assert_eq!(os_release("A=1\nVERSION_ID=\"0.2\"\n", "VERSION_ID"), Some("0.2".into()));
    assert_eq!(os_release("VERSION_ID=\"\"\n", "VERSION_ID"), None);
    assert_eq!(grub_opts("x\n  linux /k a b\n"), Some("a b".into()));
    assert_eq!(grub_opts("none"), None);
    assert_eq!(fix_grub("set x\n\tlinux /k root=a ro\n", "UUID=b", None), "set x\n\tlinux /k root=UUID=b ro\n");
}

#[test]
fn real_run() {
    assert_eq!(RealRun.run("sh", &["-c", "echo ' hi '"]), Ok("hi".into()));
    assert_eq!(RealRun.run("sh", &["-c", "echo bad >&2; exit 1"]), Err("sh: bad".into()));
    assert_eq!(RealRun.run("sh", &["-c", "exit 1"]), Err("sh failed".into()));
    assert!(RealRun.run("/nonexistent/x", &[]).unwrap_err().starts_with("/nonexistent/x: "));
    let mut lines = Vec::new();
    assert_eq!(RealRun.stream("sh", &["-c", "printf '10%%\\r20%%\\r\\n30%%\\nlast'"], &mut |l| lines.push(l.to_string())), Ok(()));
    assert_eq!(lines, ["10%", "20%", "30%", "last"]);
    assert_eq!(RealRun.stream("sh", &["-c", "echo e >&2; exit 2"], &mut |_| {}), Err("sh: e".into()));
    assert!(RealRun.stream("/nonexistent/x", &[], &mut |_| {}).is_err());
}

#[test]
fn swap_errors() {
    let t = Tmp::new("swaperr");
    // no NEW directory: moving in fails after moving out
    t.write("r/usr/x", "");
    assert!(swap(&t.0.join("r")).unwrap_err().starts_with("could not read "));
    assert!(t.has(&format!("r/{OLD}/usr/x")));
    assert!(swap(&t.0.join("missing")).is_err());
    assert!(write_atomic(&t.0.join("nodir/x"), b"").is_err());
    assert!(copy_atomic(&t.0.join("nofile"), &t.0.join("y")).is_err());
}

const REMOVED: &str = "usr/bin/old-tool\0usr/share/doc/old\0boot/vmlinuz-7.1.8-splashos\0boot/initramfs-7.1.8.img\0lib/modules/7.1.8\0not/there\0";

/// installed 0.0.1 tree + a patch 0.0.1 -> 0.0.2
fn patch_setup(t: &Tmp) -> Fake {
    setup(t);
    t.write("boot/splashos/update/pending", &pending_text("datauuid").replace("size=10\n", "size=10\nkind=patch\nfrom=0.0.1\n"));
    t.write("work/root/etc/os-release", "VERSION_ID=dev\nIMAGE_VERSION=0.0.1\n");
    t.write("work/root/boot/vmlinuz-7.1.8-splashos", "old kernel");
    t.write("work/root/boot/initramfs-7.1.8.img", "old initrd");
    t.write("work/root/lib/modules/7.1.8/modules.dep", "");
    t.write("work/root/usr/share/doc/old/README", "gone");
    t.write("work/root/usr/bin/kept", "unchanged");
    t.write("work/root/usr/bin/kept2", "a file");
    let mut f = fake(t);
    f.image_tree = vec![
        ("etc/os-release".into(), "VERSION_ID=dev\nIMAGE_VERSION=0.0.2\nPRETTY_NAME=\"SplashOS 0.0.2\"\n".into()),
        ("boot/vmlinuz-7.2.0-splashos".into(), "new kernel".into()),
        ("boot/initramfs-7.2.0.img".into(), "new initrd".into()),
        ("lib/modules/7.2.0/modules.dep".into(), "".into()),
        ("usr/bin/new-tool".into(), "new".into()),
        (".splash-delta/info".into(), "from=0.0.1\nto=0.0.2\n".into()),
        (".splash-delta/removed".into(), REMOVED.into()),
        // a file that becomes a directory
        ("usr/bin/kept2/inner".into(), "now a dir".into()),
    ];
    f.on("unsquashfs -cat", Ok(&format!("{REMOVED}usr/bin/kept2\0")));
    f
}

#[test]
fn applies_a_patch() {
    let t = Tmp::new("patch");
    let f = patch_setup(&t);
    let (r, seen) = apply(&t, &f);
    assert_eq!(r, Ok("0.0.2".into()));
    assert_eq!(t.read("work/root/usr/bin/new-tool"), "new");
    assert_eq!(t.read("work/root/usr/bin/kept"), "unchanged", "unchanged files come from the installed root");
    assert_eq!(t.read("work/root/usr/bin/kept2/inner"), "now a dir");
    assert_eq!(t.read("work/root/etc/machine-id"), "thismachine\n");
    for gone in ["usr/bin/old-tool", "usr/share/doc/old", "boot/vmlinuz-7.1.8-splashos", "lib/modules/7.1.8", ".splash-delta"] {
        assert!(!t.has(&format!("work/root/{gone}")), "{gone} still there");
    }
    assert!(t.has("work/root/lost+found/x"));
    assert_eq!(t.read("boot/splashos/7.2.0/linux"), "new kernel");
    assert!(f.ran("cp -a --reflink=auto"));
    assert!(seen.iter().any(|(_, s)| s == "Preparing the update"));
    assert!(seen.iter().any(|(_, s)| s == "Applying the update"));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
}

#[test]
fn patch_failures_keep_the_old_system() {
    let fail = |name: &str, change: &dyn Fn(&Tmp, &mut Fake), msg: &str| {
        let t = Tmp::new(name);
        let mut f = patch_setup(&t);
        change(&t, &mut f);
        let (r, _) = apply(&t, &f);
        assert_eq!(r, Err(msg.to_string()), "{name}");
        assert_eq!(t.read("work/root/usr/bin/old-tool"), "old", "{name}: old system untouched");
        assert!(!t.has("boot/splashos/update/pending"), "{name}");
        assert!(t.read("boot/splashos/update/result").starts_with("status=failed\n"), "{name}");
    };
    fail("p-wrongbase", &|t, _| t.write("work/root/etc/os-release", "VERSION_ID=dev\nIMAGE_VERSION=0.0.0\n"), "the update was made for SplashOS 0.0.1, but 0.0.0 is installed");
    fail("p-cp", &|_, f| f.on("cp", Err("No space left on device")), "could not copy the installed system: No space left on device");
    fail("p-escape", &|_, f| f.answers.borrow_mut().insert(0, ("unsquashfs -cat".into(), Ok("../../boot\0".into()))), "the update's list of removed files is damaged");
    fail("p-abs", &|_, f| f.answers.borrow_mut().insert(0, ("unsquashfs -cat".into(), Ok("/etc\0".into()))), "the update's list of removed files is damaged");
    fail("p-read", &|_, f| f.answers.borrow_mut().insert(0, ("unsquashfs -cat".into(), Err("bad superblock".into()))), "could not read the update: bad superblock");
    fail("p-result", &|_, f| f.image_tree[0].1 = "IMAGE_VERSION=0.0.3\n".into(), "the update did not produce SplashOS 0.0.2 (got 0.0.3)");
}
