//! SplashOS image updates, applied before SplashOS boots.
//!
//! SplashOS is an image: an update replaces the whole root file system.
//! The running system cannot do that to itself, so SplashOS Settings only
//! *queues* the update (its root helper `splash-update stage`): the new
//! root image (a squashfs, the same one the live ISO carries) goes to the
//! data partition (or this partition when there is none), and a queue file
//! goes here, on the boot manager partition:
//!
//! ```text
//! $BOOT/splashos/update/pending          key=value, one per line
//!   version=0.0.2                        VERSION_ID of the new image
//!   name=SplashOS 0.0.2 (Kokomi)         its PRETTY_NAME
//!   image_uuid=…                         file system holding the image
//!   image_fstype=bcachefs
//!   image_path=lib/splashos/updates/splashos-0.0.2.sqfs   (relative to it)
//!   sha256=…                             of the image file
//!   size=…                               bytes
//!   kind=full | patch                    a whole image, or a patch:
//!   from=20261201.1                      the IMAGE_VERSION it applies to
//! ```
//!
//! A patch (SplashBuilder's mkupdate.sh) is a squashfs holding only the
//! files that changed between two images, plus `.splash-delta/info`
//! (from=, to=) and `.splash-delta/removed` (NUL-separated paths: gone, or
//! of another type now). It is applied to a reflink copy of the installed
//! root (`cp --reflink=auto`: almost free on bcachefs and btrfs): removed
//! paths deleted first, then the patch unpacked over it; the result goes
//! through the same swap as a full image.
//!
//! At the next power-on the boot manager's init sees the queue and runs
//! `splash-boot-manager --apply-update` before booting anything:
//!
//! 1. verify the image (sha256)
//! 2. unpack it next to the old root (`<root>/.splash-update-new`), carry
//!    the machine ID over, point its grub.cfg at the root
//! 3. swap: old top-level entries -> `.splash-update-old`, new ones into
//!    place (renames on one file system; a state file makes an interrupted
//!    swap resumable at the next boot)
//! 4. install the new kernel + initramfs here and rewrite the SplashOS BLS
//!    entries (root= and rootfstype= stay those of the old entry)
//! 5. clean up, write `$BOOT/splashos/update/result` (status=ok|failed,
//!    version, message) for Settings to show, drop the queue
//!
//! A failure before the swap leaves the old system untouched; the queue is
//! dropped either way, so a broken update cannot loop the machine.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const PENDING: &str = "splashos/update/pending";
pub const RESULT: &str = "splashos/update/result";
const NEW: &str = ".splash-update-new";
const OLD: &str = ".splash-update-old";
const STATE: &str = ".splash-update-state";
const DEFAULT_OPTS: &str = "ro systemd.volatile=overlay quiet loglevel=3 vt.global_cursor_default=0 splashos.bootlogo";

/// A queued update (the `pending` file).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pending {
    pub version: String,
    pub name: String,
    pub image_uuid: String,
    pub image_fstype: String,
    pub image_path: String,
    pub sha256: String,
    pub size: u64,
    /// a patch from this IMAGE_VERSION (None: a full image)
    pub from: Option<String>,
}

/// `key=value` lines; `#` comments and blank lines skipped.
pub fn parse_kv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

fn kv<'a>(pairs: &'a [(String, String)], key: &str) -> &'a str {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("")
}

impl Pending {
    pub fn parse(text: &str) -> Option<Pending> {
        let p = parse_kv(text);
        let q = Pending {
            version: kv(&p, "version").into(),
            name: kv(&p, "name").into(),
            image_uuid: kv(&p, "image_uuid").into(),
            image_fstype: kv(&p, "image_fstype").into(),
            image_path: kv(&p, "image_path").trim_start_matches('/').into(),
            sha256: kv(&p, "sha256").to_ascii_lowercase(),
            size: kv(&p, "size").parse().unwrap_or(0),
            from: (kv(&p, "kind") == "patch").then(|| kv(&p, "from").to_string()),
        };
        let complete = !q.version.is_empty() && !q.image_uuid.is_empty() && !q.image_path.is_empty() && q.sha256.len() == 64;
        complete.then_some(q)
    }

    /// The queued update of the boot tree at `boot`, if any (an unreadable
    /// or incomplete queue file counts as one, so it gets reported and
    /// dropped instead of being ignored forever).
    pub fn read(boot: &Path) -> Option<Result<Pending, String>> {
        let text = std::fs::read_to_string(boot.join(PENDING)).ok()?;
        Some(Pending::parse(&text).ok_or_else(|| "the queued update is incomplete".to_string()))
    }

    pub fn title(&self) -> String {
        if self.name.is_empty() {
            format!("SplashOS {}", self.version)
        } else {
            self.name.clone()
        }
    }
}

// ---------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------

/// The tools the applier runs (mount, blkid, unsquashfs, ...), so tests can
/// stand in for them.
pub trait Run {
    /// Run, return stdout (trimmed) or the error / stderr.
    fn run(&self, cmd: &str, args: &[&str]) -> Result<String, String>;
    /// Run and hand every stdout line to `line` as it arrives.
    fn stream(&self, cmd: &str, args: &[&str], line: &mut dyn FnMut(&str)) -> Result<(), String>;
}

pub struct RealRun;

impl Run for RealRun {
    fn run(&self, cmd: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(cmd).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{cmd}: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() { format!("{cmd} failed") } else { format!("{cmd}: {err}") })
        }
    }

    fn stream(&self, cmd: &str, args: &[&str], line: &mut dyn FnMut(&str)) -> Result<(), String> {
        use std::io::{BufRead, BufReader, Read};
        let mut child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{cmd}: {e}"))?;
        let mut err = child.stderr.take().expect("piped stderr");
        let errs = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        // unsquashfs -percentage ends its lines with \r or \n
        let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => String::from_utf8_lossy(&buf).split(['\r', '\n']).filter(|l| !l.is_empty()).for_each(&mut *line),
            }
        }
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        let err = errs.join().unwrap_or_default();
        if ok {
            Ok(())
        } else {
            Err(format!("{cmd}: {}", err.trim()))
        }
    }
}

// ---------------------------------------------------------------------------
// kernel command line / BLS helpers
// ---------------------------------------------------------------------------

/// `key=value` set in a kernel command line (replaced, or added: root= first).
pub fn set_param(opts: &str, key: &str, value: &str) -> String {
    let mut found = false;
    let mut words: Vec<String> = opts
        .split_whitespace()
        .map(|w| match w.split_once('=') {
            Some((k, _)) if k == key => {
                found = true;
                format!("{key}={value}")
            }
            _ => w.to_string(),
        })
        .collect();
    if !found {
        let at = if key == "root" { 0 } else { words.len() };
        words.insert(at, format!("{key}={value}"));
    }
    words.join(" ")
}

pub fn get_param<'a>(opts: &'a str, key: &str) -> Option<&'a str> {
    opts.split_whitespace().find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}

/// The debug entry's command line (same as splashos-install writes).
pub fn debug_opts(opts: &str) -> String {
    let mut w: Vec<&str> = opts
        .split_whitespace()
        .filter(|w| !matches!(*w, "quiet" | "vt.global_cursor_default=0" | "loglevel=3" | "splashos.bootlogo"))
        .collect();
    w.extend(["systemd.show_status=1", "systemd.debug-shell=1"]);
    w.join(" ")
}

/// `KEY=value` / `KEY="value"` from os-release
pub fn os_release(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .map(|v| v.trim().trim_matches('"').to_string())
        .filter(|v| !v.is_empty())
}

/// The `linux` line's options in a grub.cfg (the image's own command line).
fn grub_opts(grub: &str) -> Option<String> {
    grub.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next() == Some("linux")).then(|| w.skip(1).collect::<Vec<_>>().join(" "))
    })
}

/// grub.cfg with root= and rootfstype= of every `linux` line replaced.
fn fix_grub(grub: &str, root: &str, fstype: Option<&str>) -> String {
    let lines: Vec<String> = grub
        .lines()
        .map(|l| {
            let indent = &l[..l.len() - l.trim_start().len()];
            let mut w = l.split_whitespace();
            if w.next() != Some("linux") {
                return l.to_string();
            }
            let kernel = w.next().unwrap_or("");
            let mut rest = set_param(&w.collect::<Vec<_>>().join(" "), "root", root);
            if let Some(fs) = fstype {
                rest = set_param(&rest, "rootfstype", fs);
            }
            format!("{indent}linux {kernel} {rest}")
        })
        .collect();
    lines.join("\n") + "\n"
}

/// IMAGE_VERSION (else VERSION_ID) of the root tree at `root`.
fn image_version(root: &Path) -> String {
    let osr = std::fs::read_to_string(root.join("etc/os-release")).or_else(|_| std::fs::read_to_string(root.join("usr/lib/os-release"))).unwrap_or_default();
    os_release(&osr, "IMAGE_VERSION").or_else(|| os_release(&osr, "VERSION_ID")).unwrap_or_default()
}

/// First directory entry whose name starts with `prefix`, sorted by name.
fn first_entry(dir: &Path, prefix: &str) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix))
        .collect();
    names.sort();
    names.into_iter().next()
}

fn io_err(what: &str) -> impl Fn(io::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// Write via a temporary file + rename: a power cut leaves the old or the
/// new file, never half of one.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("splash-tmp");
    std::fs::write(&tmp, data).map_err(io_err(&format!("could not write {}", tmp.display())))?;
    std::fs::rename(&tmp, path).map_err(io_err(&format!("could not write {}", path.display())))
}

fn copy_atomic(from: &Path, to: &Path) -> Result<(), String> {
    let tmp = to.with_extension("splash-tmp");
    std::fs::copy(from, &tmp).map_err(io_err(&format!("could not copy {}", from.display())))?;
    std::fs::rename(&tmp, to).map_err(io_err(&format!("could not write {}", to.display())))
}

// ---------------------------------------------------------------------------
// the root swap
// ---------------------------------------------------------------------------

fn swap_skip(name: &str) -> bool {
    matches!(name, NEW | OLD | STATE | "lost+found")
}

fn entries(dir: &Path) -> Result<Vec<String>, String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map_err(io_err(&format!("could not read {}", dir.display())))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !swap_skip(n))
        .collect();
    v.sort();
    Ok(v)
}

/// Phase "old": every top-level entry of the root moves into OLD.
fn swap_out(root: &Path) -> Result<(), String> {
    let old = root.join(OLD);
    std::fs::create_dir_all(&old).map_err(io_err("could not create the old-root directory"))?;
    for n in entries(root)? {
        std::fs::rename(root.join(&n), old.join(&n)).map_err(io_err(&format!("could not move /{n} aside")))?;
    }
    Ok(())
}

/// Phase "new": every entry of NEW moves to the top level.
fn swap_in(root: &Path) -> Result<(), String> {
    let new = root.join(NEW);
    for n in entries(&new)? {
        std::fs::rename(new.join(&n), root.join(&n)).map_err(io_err(&format!("could not move the new /{n} into place")))?;
    }
    std::fs::remove_dir(&new).map_err(io_err("could not remove the unpacked image directory"))
}

/// The swap, resumable: STATE says which phase was running when the
/// machine went down ("old": redo moving out, then in; "new": moving in).
fn swap(root: &Path) -> Result<(), String> {
    let state = root.join(STATE);
    let phase = std::fs::read_to_string(&state).unwrap_or_else(|_| "old".into());
    if phase.trim() == "old" {
        write_atomic(&state, b"old")?;
        swap_out(root)?;
    }
    write_atomic(&state, b"new")?;
    swap_in(root)?;
    std::fs::remove_file(&state).map_err(io_err("could not remove the update state"))
}

// ---------------------------------------------------------------------------
// apply
// ---------------------------------------------------------------------------

pub struct Applier<'a> {
    pub boot: PathBuf,
    /// mount points live here (tmpfs /run on the boot manager)
    pub work: PathBuf,
    pub run: &'a dyn Run,
    pub progress: &'a mut dyn FnMut(f64, &str),
    mounted: Vec<PathBuf>,
    remount_ro: Option<String>,
}

/// What the SplashOS entry says about the installed root.
#[derive(Debug, PartialEq)]
struct Installed {
    /// root= value (UUID=…, PARTUUID=…, /dev/…)
    root: String,
    fstype: Option<String>,
    options: String,
}

impl<'a> Applier<'a> {
    pub fn new(boot: &Path, work: &Path, run: &'a dyn Run, progress: &'a mut dyn FnMut(f64, &str)) -> Applier<'a> {
        Applier { boot: boot.into(), work: work.into(), run, progress, mounted: Vec::new(), remount_ro: None }
    }

    fn step(&mut self, fraction: f64, what: &str) {
        (self.progress)(fraction.clamp(0.0, 1.0), what);
    }

    /// Apply the queued update; the queue is gone afterwards and the result
    /// file says how it went. Returns the new version.
    pub fn apply(&mut self) -> Result<String, String> {
        let queued = Pending::read(&self.boot);
        let outcome = match queued {
            None => return Err("no update is queued".into()),
            Some(Err(e)) => self.writable().and(Err(e)),
            Some(Ok(p)) => self.writable().and_then(|_| self.apply_queued(&p)).map(|_| p),
        };
        let (status, version, message) = match &outcome {
            Ok(p) => ("ok", p.version.clone(), format!("Updated to {}", p.title())),
            Err(e) => ("failed", Pending::read(&self.boot).and_then(Result::ok).map(|p| p.version).unwrap_or_default(), e.clone()),
        };
        let result = format!("status={status}\nversion={version}\nmessage={}\n", message.replace('\n', " "));
        let _ = write_atomic(&self.boot.join(RESULT), result.as_bytes());
        let _ = std::fs::remove_file(self.boot.join(PENDING));
        self.unmount_all();
        let _ = self.run.run("sync", &[]);
        outcome.map(|p| p.version)
    }

    /// The boot manager's root (= $BOOT) is mounted read-only: remount it
    /// read-write for the duration (and back afterwards).
    fn writable(&mut self) -> Result<(), String> {
        let boot = self.boot.to_string_lossy().into_owned();
        let target = self.run.run("findmnt", &["-nro", "TARGET", "-T", &boot]).unwrap_or_default();
        let opts = self.run.run("findmnt", &["-nro", "OPTIONS", "-T", &boot]).unwrap_or_default();
        if !target.is_empty() && opts.split(',').any(|o| o == "ro") {
            self.run.run("mount", &["-o", "remount,rw", &target]).map_err(|e| format!("could not make the boot partition writable: {e}"))?;
            self.remount_ro = Some(target);
        }
        Ok(())
    }

    fn mount(&mut self, dev: &str, at: &Path, fstype: Option<&str>) -> Result<(), String> {
        std::fs::create_dir_all(at).map_err(io_err(&format!("could not create {}", at.display())))?;
        let at_s = at.to_string_lossy().into_owned();
        let mut args = vec!["-o", "rw"];
        if let Some(t) = fstype.filter(|t| !t.is_empty()) {
            args.extend(["-t", t]);
        }
        args.extend([dev, at_s.as_str()]);
        self.run.run("mount", &args)?;
        self.mounted.push(at.into());
        Ok(())
    }

    fn unmount_all(&mut self) {
        while let Some(at) = self.mounted.pop() {
            let _ = self.run.run("umount", &[&at.to_string_lossy()]);
        }
        if let Some(target) = self.remount_ro.take() {
            let _ = self.run.run("mount", &["-o", "remount,ro", &target]);
        }
    }

    /// root= → device node
    fn device(&self, spec: &str) -> Result<String, String> {
        let dev = if let Some(u) = spec.strip_prefix("UUID=") {
            self.run.run("blkid", &["-U", u])
        } else if spec.starts_with("PARTUUID=") || spec.starts_with("LABEL=") {
            self.run.run("blkid", &["-o", "device", "-t", spec]).map(|s| s.lines().next().unwrap_or("").to_string())
        } else {
            Ok(spec.to_string())
        };
        dev.ok().filter(|d| d.starts_with('/')).ok_or_else(|| format!("no device for {spec}"))
    }

    /// The SplashOS entry: loader.conf's default when it is one of ours,
    /// else the first splashos-*.conf that is not a debug entry.
    fn installed(&self) -> Result<Installed, String> {
        let entries = self.boot.join("loader/entries");
        let mut names: Vec<String> = std::fs::read_dir(&entries)
            .map_err(|_| "the boot manager has no SplashOS entry".to_string())?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("splashos-") && !n.starts_with("splashos-debug-") && n.ends_with(".conf"))
            .collect();
        names.sort();
        let default = std::fs::read_to_string(self.boot.join("loader/loader.conf"))
            .ok()
            .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("default").map(|v| v.trim().trim_end_matches('*').to_string())));
        let pick = default
            .and_then(|d| names.iter().find(|n| n.starts_with(&d) && !d.is_empty()).cloned())
            .or_else(|| names.first().cloned())
            .ok_or_else(|| "the boot manager has no SplashOS entry".to_string())?;
        let text = std::fs::read_to_string(entries.join(&pick)).map_err(io_err(&format!("could not read {pick}")))?;
        let options = text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("options"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" ");
        let root = get_param(&options, "root").ok_or_else(|| format!("{pick} has no root="))?.to_string();
        let fstype = get_param(&options, "rootfstype").map(String::from);
        Ok(Installed { root, fstype, options })
    }

    fn apply_queued(&mut self, p: &Pending) -> Result<(), String> {
        let title = p.title();
        self.step(0.0, &format!("Preparing {title}"));
        let inst = self.installed()?;
        // the bcachefs module is out of tree: load it before mounting
        if inst.fstype.as_deref() == Some("bcachefs") || p.image_fstype == "bcachefs" {
            let _ = self.run.run("modprobe", &["bcachefs"]);
        }
        let root_dev = self.device(&inst.root)?;
        let root = self.work.join("root");
        self.mount(&root_dev, &root, inst.fstype.as_deref()).map_err(|e| format!("could not mount the SplashOS partition: {e}"))?;

        // an interrupted swap is finished first: the new image is already
        // unpacked (and the old one partly moved away)
        if !root.join(STATE).exists() {
            let image = self.image(p)?;
            self.step(0.02, "Checking the update");
            let sum = self.run.run("sha256sum", &[&image.to_string_lossy()]).map_err(|e| format!("could not read the update: {e}"))?;
            if sum.split_whitespace().next().unwrap_or("") != p.sha256 {
                return Err("the update is damaged (checksum mismatch)".into());
            }
            match &p.from {
                None => self.unpack(&image, &root)?,
                Some(from) => self.patch(&image, &root, from, &p.version)?,
            }
            self.finish_new(&root, &inst)?;
        }

        self.step(0.86, "Replacing the system");
        swap(&root)?;
        self.step(0.9, "Installing the kernel");
        self.install_kernel(&root, &inst, p)?;
        self.step(0.95, "Cleaning up");
        let _ = std::fs::remove_dir_all(root.join(OLD));
        if let Ok(image) = self.image(p) {
            let _ = std::fs::remove_file(image);
        }
        self.step(1.0, &format!("{title} is installed"));
        Ok(())
    }

    /// Where the image file is: on this partition, or on a file system that
    /// gets mounted under work/store.
    fn image(&mut self, p: &Pending) -> Result<PathBuf, String> {
        let dev = self.device(&format!("UUID={}", p.image_uuid)).map_err(|_| "the partition holding the update is missing".to_string())?;
        let boot = self.boot.to_string_lossy().into_owned();
        let boot_dev = self.run.run("findmnt", &["-nro", "SOURCE", "-T", &boot]).unwrap_or_default();
        let base = if boot_dev.split('[').next() == Some(dev.as_str()) {
            let target = self.run.run("findmnt", &["-nro", "TARGET", "-T", &boot]).unwrap_or_else(|_| boot.clone());
            PathBuf::from(if target.is_empty() { boot } else { target })
        } else {
            let store = self.work.join("store");
            if !self.mounted.contains(&store) {
                let fstype = Some(p.image_fstype.as_str());
                self.mount(&dev, &store, fstype).map_err(|e| format!("could not mount the partition holding the update: {e}"))?;
            }
            store
        };
        let image = base.join(&p.image_path);
        if image.is_file() {
            Ok(image)
        } else {
            Err(format!("the update image is missing ({})", p.image_path))
        }
    }

    /// unsquashfs `image` into `dest` (over what is there), progress
    /// mapped onto [from, to].
    fn unsquash(&mut self, image: &Path, dest: &Path, from: f64, to: f64, what: &str) -> Result<(), String> {
        let dest_s = dest.to_string_lossy().into_owned();
        let progress = &mut *self.progress;
        self.run
            .stream("unsquashfs", &["-f", "-percentage", "-d", &dest_s, &image.to_string_lossy()], &mut |l| {
                if let Ok(pct) = l.trim().trim_end_matches('%').parse::<f64>() {
                    progress(from + (to - from) * pct / 100.0, what);
                }
            })
            .map_err(|e| format!("could not unpack the update: {e}"))
    }

    fn fresh_new(&self, root: &Path) -> PathBuf {
        let new = root.join(NEW);
        let _ = std::fs::remove_dir_all(&new);
        let _ = std::fs::remove_dir_all(root.join(OLD));
        new
    }

    fn unpack(&mut self, image: &Path, root: &Path) -> Result<(), String> {
        let new = self.fresh_new(root);
        self.step(0.05, "Unpacking the update");
        self.unsquash(image, &new, 0.05, 0.85, "Unpacking the update")
    }

    /// A patch: copy of the installed root (reflinks), the changed files
    /// over it, the removed ones deleted.
    fn patch(&mut self, image: &Path, root: &Path, from: &str, to: &str) -> Result<(), String> {
        let installed = image_version(root);
        if installed != from {
            return Err(format!("the update was made for SplashOS {from}, but {installed} is installed"));
        }
        let new = self.fresh_new(root);
        std::fs::create_dir_all(&new).map_err(io_err("could not create the update directory"))?;
        let names = entries(root)?;
        for (i, n) in names.iter().enumerate() {
            self.step(0.05 + 0.35 * i as f64 / names.len() as f64, "Preparing the update");
            let (src, dst) = (root.join(n).to_string_lossy().into_owned(), new.join(n).to_string_lossy().into_owned());
            self.run.run("cp", &["-a", "--reflink=auto", &src, &dst]).map_err(|e| format!("could not copy the installed system: {e}"))?;
        }
        self.step(0.4, "Applying the update");
        let image_s = image.to_string_lossy().into_owned();
        let removed = self.run.run("unsquashfs", &["-cat", &image_s, ".splash-delta/removed"]).map_err(|e| format!("could not read the update: {e}"))?;
        for path in removed.split('\0').filter(|p| !p.is_empty()) {
            let rel = Path::new(path);
            if rel.is_absolute() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                return Err("the update's list of removed files is damaged".into());
            }
            let p = new.join(rel);
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p),
                Ok(_) => std::fs::remove_file(&p),
                Err(_) => Ok(()),
            }
            .map_err(io_err(&format!("could not remove /{}", rel.display())))?;
        }
        self.unsquash(image, &new, 0.4, 0.8, "Applying the update")?;
        let _ = std::fs::remove_dir_all(new.join(".splash-delta"));
        let result = image_version(&new);
        if result != to {
            return Err(format!("the update did not produce SplashOS {to} (got {result})"));
        }
        Ok(())
    }

    /// Checks + this machine's identity on the unpacked new root.
    fn finish_new(&mut self, root: &Path, inst: &Installed) -> Result<(), String> {
        let new = root.join(NEW);
        for f in ["etc/os-release", "boot", "lib/modules"] {
            if !new.join(f).exists() && !new.join("usr").join(f).exists() {
                return Err(format!("the update is not a SplashOS image (no /{f})"));
            }
        }
        // this machine's identity, not the build machine's
        if let Ok(id) = std::fs::read(root.join("etc/machine-id")) {
            std::fs::write(new.join("etc/machine-id"), id).map_err(io_err("could not keep the machine ID"))?;
        }
        let grub = new.join("boot/grub/grub.cfg");
        if let Ok(g) = std::fs::read_to_string(&grub) {
            std::fs::write(&grub, fix_grub(&g, &inst.root, inst.fstype.as_deref())).map_err(io_err("could not update grub.cfg"))?;
        }
        Ok(())
    }

    fn install_kernel(&mut self, root: &Path, inst: &Installed, p: &Pending) -> Result<(), String> {
        let no_kernel = || "the update has no kernel/initramfs in /boot".to_string();
        let kver = first_entry(&root.join("lib/modules"), "").ok_or_else(no_kernel)?;
        let kernel = first_entry(&root.join("boot"), "vmlinuz-").ok_or_else(no_kernel)?;
        let initrd = root.join(format!("boot/initramfs-{kver}.img"));
        if !initrd.is_file() {
            return Err(no_kernel());
        }
        let osr = std::fs::read_to_string(root.join("etc/os-release")).unwrap_or_default();
        let version = os_release(&osr, "VERSION_ID").unwrap_or_else(|| p.version.clone());
        let name = os_release(&osr, "PRETTY_NAME").unwrap_or_else(|| p.title());

        let kdir = self.boot.join("splashos").join(&kver);
        std::fs::create_dir_all(&kdir).map_err(io_err("could not create the kernel directory"))?;
        copy_atomic(&root.join("boot").join(&kernel), &kdir.join("linux"))?;
        copy_atomic(&initrd, &kdir.join("initrd"))?;

        // the image's own command line, on this machine's root
        let grub = std::fs::read_to_string(root.join("boot/grub/grub.cfg")).ok();
        let mut opts = grub.as_deref().and_then(grub_opts).filter(|o| !o.is_empty()).unwrap_or_else(|| {
            if inst.options.is_empty() {
                DEFAULT_OPTS.into()
            } else {
                inst.options.clone()
            }
        });
        opts = set_param(&opts, "root", &inst.root);
        if let Some(fs) = &inst.fstype {
            opts = set_param(&opts, "rootfstype", fs);
        }
        let entries = self.boot.join("loader/entries");
        let entry = |title: &str, o: &str| format!("title   {title}\nlinux   /splashos/{kver}/linux\ninitrd  /splashos/{kver}/initrd\noptions {o}\n");
        let main = format!("splashos-{version}.conf");
        let debug = format!("splashos-debug-{version}.conf");
        write_atomic(&entries.join(&main), entry(&name, &opts).as_bytes())?;
        write_atomic(&entries.join(&debug), entry(&format!("{name} (debug)"), &debug_opts(&opts)).as_bytes())?;
        for n in std::fs::read_dir(&entries).map_err(io_err("could not read the boot entries"))?.filter_map(|e| e.ok()) {
            let n = n.file_name().to_string_lossy().into_owned();
            if n.starts_with("splashos-") && n.ends_with(".conf") && n != main && n != debug {
                let _ = std::fs::remove_file(entries.join(&n));
            }
        }
        let conf = self.boot.join("loader/loader.conf");
        let old = std::fs::read_to_string(&conf).unwrap_or_else(|_| "timeout 3\n".into());
        let mut lines: Vec<String> = old.lines().filter(|l| !l.trim_start().starts_with("default")).map(String::from).collect();
        lines.push(format!("default splashos-{version}*"));
        write_atomic(&conf, (lines.join("\n") + "\n").as_bytes())?;
        // kernels of older versions
        for d in std::fs::read_dir(self.boot.join("splashos")).map_err(io_err("could not read the kernels"))?.filter_map(|e| e.ok()) {
            let n = d.file_name().to_string_lossy().into_owned();
            if n != kver && n != "update" && d.path().is_dir() {
                let _ = std::fs::remove_dir_all(d.path());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
