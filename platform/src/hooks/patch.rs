//! Transactional application of byte patches.

use super::pass::Pass;
use super::watch::Watched;
use super::with_writable;
use crate::Hex;
use crate::modules::in_host_image;
use crate::untrusted::read_exact;
use neopatch_policy::x86::patch::{DirectCall, MAX_PATCH_LEN, PatchSite, call_target};
use std::process::abort;
use std::ptr::{copy_nonoverlapping, with_exposed_provenance, with_exposed_provenance_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{error, warn};

/// A descriptor's patch site.
#[derive(Clone, Copy)]
pub(crate) struct Site {
    patch: PatchSite,
    /// Where to store the address of the original callee for a direct call that is redirected to a thunk.
    callee: Option<&'static AtomicUsize>,
    /// The import whose hook is the site's target. It is watched once the site is applied.
    pub(crate) import: Option<&'static Watched>,
}

impl Site {
    /// A site that makes `call` call `thunk` instead.
    /// The loaded address of the original callee is stored in `callee` just before the site is written.
    pub(crate) fn thunked(call: DirectCall, thunk: usize, callee: &'static AtomicUsize, name: &'static str) -> Self {
        Self {
            callee: Some(callee),
            ..Self::from(call.rewrite(thunk, name))
        }
    }

    /// A site that redirects a call of `import` or a load of its slot to the import's hook.
    /// The import is watched once all sites in the transaction are applied.
    pub(super) fn watching(patch: PatchSite, import: &'static Watched) -> Self {
        Self { import: Some(import), ..Self::from(patch) }
    }

    /// The site in a host loaded `slide` bytes from its preferred base.
    pub(crate) fn rebase(self, slide: usize) -> Self {
        Self { patch: self.patch.rebase(slide), ..self }
    }

    /// Writes the site if it still holds its expected bytes. If this fails, then the site is unchanged.
    ///
    /// # Safety
    ///
    /// Nothing may execute the site during this call.
    unsafe fn write(&self) -> Result<(), RefusalKind> {
        let Self { patch, callee, .. } = self;
        if !holds_in_host(patch) {
            return Err(RefusalKind::Mismatch);
        }
        if let Some(callee) = callee {
            // The site has already been rebased, and a relative call does not depend on where the image is loaded.
            let target = call_target(patch.addr(), patch.expected()).unwrap();
            // No ordering is needed because the boot ends before any game code runs.
            callee.store(target, Ordering::Relaxed);
        }
        if !unsafe { write_at(patch.addr(), patch.replacement()) } {
            return Err(RefusalKind::Protect);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) const fn patch(&self) -> &PatchSite {
        &self.patch
    }
}

impl From<PatchSite> for Site {
    fn from(patch: PatchSite) -> Self {
        Self { patch, callee: None, import: None }
    }
}

/// A descriptor's sites, all of which hold their expected bytes. This means the host is the descriptor's build.
pub(crate) struct Survey {
    sites: Vec<Site>,
}

impl Survey {
    /// Checks `sites`. Returns `None` if any of them does not hold its expected bytes.
    pub(crate) fn take(sites: Vec<Site>) -> Option<Self> {
        sites
            .iter()
            .all(|site| holds_in_host(&site.patch))
            .then_some(Self { sites })
    }

    /// Applies the sites as one transaction. Each site is checked again just before it is written.
    /// Imports are only watched if every site is applied.
    ///
    /// Returns the first site that fails, after restoring the ones already written.
    /// If any of those cannot be restored, then the process is aborted.
    ///
    /// # Safety
    ///
    /// Each site's replacement must be correct for the host's code.
    pub(crate) unsafe fn apply(self, pass: &Pass) -> Result<Applied, Refusal> {
        let mut applied = Applied { sites: Vec::with_capacity(self.sites.len()) };
        for site in self.sites {
            // SAFETY: Nothing executes the host's code during the pass.
            if let Err(kind) = unsafe { site.write() } {
                unsafe { applied.restore() };
                return Err(Refusal {
                    kind,
                    addr: site.patch.addr(),
                    name: site.patch.name(),
                });
            }
            applied.sites.push(site);
        }
        for import in applied.sites.iter().filter_map(|site| site.import) {
            import.watch(pass);
        }
        Ok(applied)
    }
}

/// Sites that were written.
pub(crate) struct Applied {
    sites: Vec<Site>,
}

impl Applied {
    /// Restores the original bytes of every site. If a site cannot be made writable, then the process is aborted
    /// since the hooks that the sites lead to only work after a successful boot.
    ///
    /// # Safety
    ///
    /// Nothing may execute the sites during this call.
    unsafe fn restore(&self) {
        for Site { patch, .. } in &self.sites {
            if !unsafe { write_at(patch.addr(), patch.expected()) } {
                error!(
                    kind = "patch_restore_failed",
                    addr = %Hex(patch.addr()),
                    name = patch.name(),
                );
                abort();
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.sites.len()
    }

    /// Re-reads every site. Returns the ones that are still intact.
    pub(crate) fn recheck(&self) -> Vec<&Site> {
        self.sites.iter().filter(|site| holds_written(&site.patch)).collect()
    }
}

/// The first site that could not be applied.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Refusal {
    pub(crate) kind: RefusalKind,
    pub(crate) addr: usize,
    pub(crate) name: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefusalKind {
    /// The site no longer held its expected bytes just before it was to be written.
    Mismatch,
    /// The site could not be made writable.
    Protect,
}

/// Read the bytes at `site` into `buf`. Returns `None` if the bytes cannot be read.
fn read_site<'a>(site: &PatchSite, buf: &'a mut [u8; MAX_PATCH_LEN]) -> Option<&'a [u8]> {
    let found = &mut buf[..site.expected().len()];
    read_exact(with_exposed_provenance(site.addr()), found).then_some(found)
}

/// Whether `site` is in the host's image and holds its expected bytes.
fn holds_in_host(site: &PatchSite) -> bool {
    in_host_image(site.addr(), site.expected().len())
        && read_site(site, &mut [0; MAX_PATCH_LEN]) == Some(site.expected())
}

/// Whether the site holds the bytes written to it.
fn holds_written(site: &PatchSite) -> bool {
    let written = site.replacement();
    let mut buf = [0; MAX_PATCH_LEN];
    let seen = read_site(site, &mut buf);
    let holds = seen == Some(written);
    if !holds {
        warn!(
            kind = "patch_displaced",
            addr = %Hex(site.addr()),
            name = site.name(),
            ours = format_args!("{written:02x?}"),
            seen = seen.map(|seen| display(format!("{seen:02x?}"))),
        );
    }
    holds
}

/// Writes `src` to `addr`. Returns whether the memory could be made writable.
///
/// # Safety
///
/// `[addr, addr + src.len())` must be in the host's image, and nothing may execute it during this call.
unsafe fn write_at(addr: usize, src: &[u8]) -> bool {
    let dst = with_exposed_provenance_mut(addr);
    unsafe {
        with_writable(dst, src.len(), || {
            copy_nonoverlapping(src.as_ptr(), dst, src.len());
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{RefusalKind, Site, Survey, write_at};
    use crate::hooks::pass::Pass;
    use crate::hooks::watch::{Route, Watched};
    use neopatch_policy::x86::patch::{DirectCall, PatchSite};
    use std::ptr::read_volatile;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualProtect};

    // The tests use statics as the host's code since they are in the test binary's image.

    fn exposed(bytes: *mut [u8; 4]) -> usize {
        bytes.expose_provenance()
    }

    fn read(bytes: *mut [u8; 4]) -> [u8; 4] {
        unsafe { read_volatile(bytes) }
    }

    #[test]
    fn apply_recheck_and_restore() {
        static mut CODE: [u8; 4] = [0x72, 0x08, 0x75, 0x05];

        let code = &raw mut CODE;
        let base = exposed(code);
        let sites = vec![
            PatchSite::replace(base, &[0x72, 0x08], &[0xeb, 0x4a], "first").into(),
            PatchSite::replace(base + 2, &[0x75], &[0xeb], "second").into(),
        ];
        let survey = Survey::take(sites).expect("every site matches");
        let applied = unsafe { survey.apply(&Pass::in_dll_main()) }.unwrap();
        assert_eq!(read(code), [0xeb, 0x4a, 0xeb, 0x05]);
        assert_eq!(applied.recheck().len(), 2);

        assert!(unsafe { write_at(base + 2, &[0x90]) });
        assert_eq!(applied.recheck().len(), 1);

        unsafe { applied.restore() };
        assert_eq!(read(code), [0x72, 0x08, 0x75, 0x05]);
    }

    #[test]
    fn thunked_call() {
        // `call +0x20; ret`
        static mut CODE: [u8; 6] = [0xe8, 0x20, 0x00, 0x00, 0x00, 0xc3];
        static CALLEE: AtomicUsize = AtomicUsize::new(0);

        let code = &raw mut CODE;
        let loaded = code.expose_provenance();
        let slide = 0x0010_0000;
        let preferred = loaded.wrapping_sub(slide);
        let call = DirectCall { at: preferred, callee: preferred + 0x25 };
        let thunk = loaded + 0x1000;
        let site = Site::thunked(call, thunk, &CALLEE, "thunked").rebase(slide);
        let survey = Survey::take(vec![site]).expect("the site matches");
        assert_eq!(CALLEE.load(Ordering::Relaxed), 0);

        let applied = unsafe { survey.apply(&Pass::in_dll_main()) }.unwrap();
        assert_eq!(CALLEE.load(Ordering::Relaxed), loaded + 0x25);
        assert_eq!(unsafe { read_volatile(code) }, [0xe8, 0xfb, 0x0f, 0x00, 0x00, 0xc3]);

        unsafe { applied.restore() };
        assert_eq!(unsafe { read_volatile(code) }, [0xe8, 0x20, 0x00, 0x00, 0x00, 0xc3]);
    }

    #[test]
    fn watched_imports() {
        static mut CODE: [u8; 4] = [0x72, 0x08, 0x75, 0x05];
        static IMPORT: Watched = Watched::new("GetTickCount", Route::CallSites { forwards: true });

        let code = &raw mut CODE;
        let base = exposed(code);
        let sites = || {
            vec![
                Site::watching(PatchSite::replace(base, &[0x72, 0x08], &[0xeb, 0x4a], "first"), &IMPORT),
                Site::watching(PatchSite::replace(base + 2, &[0x75], &[0xeb], "second"), &IMPORT),
            ]
        };

        let survey = Survey::take(sites()).expect("every site matches");
        assert!(unsafe { write_at(base + 2, &[0x74]) });
        unsafe { survey.apply(&Pass::in_dll_main()) }
            .err()
            .expect("the second site changed");
        assert!(IMPORT.now().is_none());

        assert!(unsafe { write_at(base + 2, &[0x75]) });
        let survey = Survey::take(sites()).expect("every site matches");
        assert!(IMPORT.now().is_none());
        unsafe { survey.apply(&Pass::in_dll_main()) }.unwrap();
        assert_eq!(read(code), [0xeb, 0x4a, 0xeb, 0x05]);
        assert!(IMPORT.now().is_some());
    }

    #[test]
    fn site_changed_after_survey() {
        static mut CODE: [u8; 4] = [0x72, 0x08, 0x75, 0x05];

        let code = &raw mut CODE;
        let base = exposed(code);
        let sites = vec![
            PatchSite::replace(base, &[0x72, 0x08], &[0xeb, 0x4a], "first").into(),
            PatchSite::replace(base + 2, &[0x75], &[0xeb], "second").into(),
        ];
        let survey = Survey::take(sites).expect("every site matches");
        assert!(unsafe { write_at(base + 2, &[0x74]) });
        let refusal = unsafe { survey.apply(&Pass::in_dll_main()) }
            .err()
            .expect("the second site changed");
        assert_eq!(refusal.kind, RefusalKind::Mismatch);
        assert_eq!(refusal.addr, base + 2);
        assert_eq!(read(code), [0x72, 0x08, 0x74, 0x05]);
    }

    #[test]
    fn mismatched_site() {
        static mut CODE: [u8; 4] = [0x72, 0x08, 0xe8, 0x00];

        let base = exposed(&raw mut CODE);
        let sites = vec![
            PatchSite::replace(base, &[0x72, 0x08], &[0xeb, 0x4a], "held").into(),
            PatchSite::replace(base + 2, &[0xff, 0x15], &[0x90, 0x90], "changed").into(),
        ];
        assert!(Survey::take(sites).is_none());
    }

    #[test]
    fn site_outside_host_image() {
        // Reading the null page would cause a fault.
        assert!(Survey::take(vec![PatchSite::replace(0x10, &[0x00], &[0x90], "null page").into()]).is_none());
    }

    /// A page whose protection can be changed without affecting anything else.
    #[repr(align(4096))]
    struct Page([u8; 4096]);

    #[test]
    fn unreadable_site() {
        static mut PAGE: Page = Page([0x72; 4096]);

        let page = &raw mut PAGE;
        let at = unsafe { &raw mut (*page).0[0x800] };
        let site = || PatchSite::replace(at.expose_provenance(), &[0x72, 0x72], &[0xeb, 0x4a], "guarded").into();
        assert!(Survey::take(vec![site()]).is_some());

        let protect = |to| {
            let mut old = 0;
            let changed = unsafe { VirtualProtect(page.cast(), size_of::<Page>(), to, &raw mut old) };
            assert_ne!(changed, 0);
            old
        };
        let before = protect(PAGE_NOACCESS);
        let survey = Survey::take(vec![site()]);
        protect(before);
        assert!(survey.is_none());
    }
}
