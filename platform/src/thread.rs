//! Primitives for render-thread identity and state management.
//!
//! The render thread is the one that makes the game's first `Direct3DCreate9` or `Direct3DCreate8` call.
//! It is not determined in `DllMain` because that may run on a short-lived thread of a launcher. For example, thprac's launcher
//! starts the game suspended and runs its own thread in it first, and the loader calls `DllMain` on the first thread that runs.

use std::cell::{Ref, RefCell, RefMut};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU32, Ordering};
use tracing::{info, warn};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// The ID of the render thread. 0 if it has not been claimed.
static MAIN_TID: AtomicU32 = AtomicU32::new(0);

/// A witness that the current thread is the render thread.
/// This assumes the render thread never ends, since otherwise its ID could be reused for a new thread.
pub(crate) struct MainToken(PhantomData<*const ()>);

impl MainToken {
    /// Claims the calling thread as the render thread. Returns `None` if the render thread has already been claimed.
    pub(crate) fn claim() -> Option<Self> {
        let current = unsafe { GetCurrentThreadId() };
        match MAIN_TID.compare_exchange(0, current, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => {
                info!(kind = "main_thread_claimed", tid = current);
                Some(Self(PhantomData))
            }
            Err(existing) if existing == current => None,
            Err(existing) => {
                warn!(kind = "main_token_off_main", current, main = existing);
                None
            }
        }
    }

    /// The token for the calling thread. Returns `None` if it is not the render thread.
    ///
    /// This should only be called where the game calls into neopatch, with the token passed down from there.
    /// Taking a token exclusively only rules out borrows made with that same token.
    pub(crate) fn current() -> Option<Self> {
        let claimed = MAIN_TID.load(Ordering::Relaxed);
        (claimed != 0 && claimed == unsafe { GetCurrentThreadId() }).then_some(Self(PhantomData))
    }
}

/// A [`RefCell`] that can only be borrowed on the render thread. This is used for state in objects that are reachable from any thread,
/// such as COM wrappers. Borrowing requires a [`MainToken`], so code that can run on any thread must handle
/// not having access to the state.
pub(crate) struct MainRefCell<T>(RefCell<T>);

// SAFETY: Every borrow requires `&MainToken`, which is `!Send`, so only the render thread uses the inner `RefCell`
// through a shared reference. `Self::get_mut` and dropping require exclusive access, but they may happen on any thread,
// so `T` must be `Send`.
unsafe impl<T: Send> Sync for MainRefCell<T> {}

impl<T> MainRefCell<T> {
    pub(crate) const fn new(v: T) -> Self {
        Self(RefCell::new(v))
    }

    /// Borrows the state.
    ///
    /// # Panics
    ///
    /// Panics if the state is mutably borrowed.
    pub(crate) fn borrow<'a>(&'a self, _tok: &'a MainToken) -> Shared<'a, T> {
        Shared(self.0.borrow())
    }

    /// Mutably borrows the state.
    ///
    /// # Panics
    ///
    /// Panics if the state is borrowed.
    pub(crate) fn borrow_mut<'a>(&'a self, _tok: &'a MainToken) -> Exclusive<'a, T> {
        Exclusive(self.0.borrow_mut())
    }

    /// The state.
    pub(crate) fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }
}

// `Shared` and `Exclusive` exist so that Clippy's `significant_drop_in_scrutinee` lint can apply to them. A borrow in the scrutinee
// of a `match` or `if let` statement lasts through every branch, so re-borrowing the state in one would abort the game.

/// A borrow of a [`MainRefCell`]'s state.
#[clippy::has_significant_drop]
pub(crate) struct Shared<'a, T>(Ref<'a, T>);

impl<T> Deref for Shared<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// A mutable borrow of a [`MainRefCell`]'s state.
#[clippy::has_significant_drop]
pub(crate) struct Exclusive<'a, T>(RefMut<'a, T>);

impl<T> Deref for Exclusive<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Exclusive<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

#[cfg(test)]
mod tests {
    use super::MainToken;
    use std::thread::spawn;

    #[test]
    fn claiming_render_thread() {
        // Each test runs in its own process (`panic-abort-tests`), so no other test has claimed the render thread.
        assert!(MainToken::current().is_none());
        let _tok = MainToken::claim().expect("unclaimed");
        assert!(MainToken::claim().is_none());
        assert!(MainToken::current().is_some());
        spawn(|| {
            assert!(MainToken::claim().is_none());
            assert!(MainToken::current().is_none());
        })
        .join()
        .unwrap();
        assert!(MainToken::current().is_some());
    }
}
