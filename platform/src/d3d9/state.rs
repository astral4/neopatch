//! State of a planned device.

use super::device_window::DeviceWindow;
use super::failure::Failure;
use super::presenter::{DummyWindow, Presenter};
use super::scale_pass::ScalePass;
use crate::clock::now;
use crate::thread::{MainRefCell, MainToken};
use neopatch_policy::display::{NonEmptySize, Presentation};
use neopatch_policy::stats::Tally;
use std::mem::replace;
use windows::Win32::Graphics::Direct3D9::{D3DFORMAT, D3DPRESENT_PARAMETERS, IDirect3DDevice9Ex, IDirect3DSurface9};
use windows::core::HRESULT;
use windows_sys::Win32::Foundation::HWND;

/// A Direct3D 9 swap chain that shows a device's frames. For a window or popup, [`Self::FlipEx`] is tried first, then
/// [`Self::Blit`]. For exclusive fullscreen, [`Self::Exclusive`] is tried. [`Self::Original`] is the last resort for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Chain {
    /// A flip-model swap chain on the window.
    FlipEx,
    /// A discard swap chain on the window. Used if flip model is refused.
    Blit,
    /// A discard swap chain at the desktop's mode in exclusive fullscreen.
    Exclusive,
    /// The swap chain requested by the game.
    Original,
}

/// A rung of the attempt ladder. This is also how a device on that rung shows its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rung {
    /// Frames are shown through DXGI. Direct3D 9's own swap chain is a dummy on a hidden window.
    Dxgi,
    /// Frames are shown through a Direct3D 9 swap chain.
    D3d9(Chain),
}

impl Rung {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Dxgi => "dxgi",
            Self::D3d9(Chain::FlipEx) => "flipex",
            Self::D3d9(Chain::Blit) => "blit",
            Self::D3d9(Chain::Exclusive) => "exclusive",
            Self::D3d9(Chain::Original) => "original",
        }
    }

    /// Whether the rung shows frames through a flip-model swap chain on the game's window.
    /// Once this happens, copying swap chains no longer show anything there.
    pub(super) const fn is_flip_model(self) -> bool {
        matches!(self, Self::Dxgi | Self::D3d9(Chain::FlipEx))
    }

    /// Whether the rung's swap chain is resized to match the window's client area.
    /// In exclusive fullscreen, the swap chain has the size of the display's mode.
    /// On the game's own request, the game chose the size and may be holding the back buffer.
    pub(super) const fn follows_window(self) -> bool {
        matches!(self, Self::Dxgi | Self::D3d9(Chain::FlipEx | Chain::Blit))
    }
}

/// What shows a planned device's frames. Set when the device is created and only changed by [`Self::change`] and [`DeviceState::release`].
pub(super) enum Output {
    /// A Direct3D 9 swap chain on the game's window, or the display's in exclusive fullscreen.
    D3d9(Chain),
    /// The presenter's swap chain on the game's window. Direct3D 9's own swap chain is a dummy on the hidden window.
    /// The presenter also holds the frame in flight.
    Dxgi {
        presenter: Box<Presenter>,
        dummy: DummyWindow,
    },
    /// Nothing. Every shown present returns `D3DERR_DEVICELOST` until the game successfully resets the device.
    /// This is the state after a failed reset and after the presenter failed and Direct3D 9 could not take the window.
    /// The hidden window is kept as long as Direct3D 9's swap chain is on it.
    ///
    /// All supported games reset their device when a present fails and retry every frame. We don't use `D3DERR_DEVICENOTRESET`
    /// because it leads to the reset in the game's main loop, and th06–th13 exit if that reset fails.
    /// `TestCooperativeLevel` always returns `D3D_OK`, like for any Direct3D 9Ex device.
    Lost { dummy: Option<DummyWindow> },
}

impl Output {
    /// Takes the output out of `state`, changes it using `with`, and puts it back. Returns the result of `with`.
    /// The output must match the actual state of the device when `with` returns.
    ///
    /// Nothing is borrowed with `tok` while `with` runs, since calls to Direct3D may run the window's procedure.
    /// If that procedure uses the device, then the device looks lost. Returns `None` without running `with`
    /// if the output is already taken (i.e. if this call is nested in another one).
    pub(super) fn change<R>(
        tok: &mut MainToken,
        state: &MainRefCell<DeviceState>,
        with: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        let mut output = state.borrow_mut(tok).output.take()?;
        let result = with(&mut output);
        state.borrow_mut(tok).output = Some(output);
        Some(result)
    }

    /// The device's rung. Returns `None` if the device is lost.
    pub(super) const fn rung(&self) -> Option<Rung> {
        match self {
            Self::D3d9(chain) => Some(Rung::D3d9(*chain)),
            Self::Dxgi { .. } => Some(Rung::Dxgi),
            Self::Lost { .. } => None,
        }
    }

    /// Marks the device as lost. The presenter (if there is one) is dropped along with its frame in flight, freeing the game's window.
    /// The hidden window is kept because Direct3D 9's swap chain is still on it.
    pub(super) fn lose(&mut self) {
        let dummy = match replace(self, Self::Lost { dummy: None }) {
            Self::D3d9(_) => None,
            Self::Dxgi { presenter, dummy } => {
                drop(presenter);
                Some(dummy)
            }
            Self::Lost { dummy } => dummy,
        };
        *self = Self::Lost { dummy };
    }

    #[cfg(test)]
    pub(super) const fn presenter(&self) -> Option<&Presenter> {
        match self {
            Self::Dxgi { presenter, .. } => Some(presenter),
            Self::D3d9(_) | Self::Lost { .. } => None,
        }
    }

    /// The hidden window if Direct3D 9's swap chain is on it.
    #[cfg(test)]
    pub(super) const fn dummy(&self) -> Option<&DummyWindow> {
        match self {
            Self::Dxgi { dummy, .. } => Some(dummy),
            Self::Lost { dummy } => dummy.as_ref(),
            Self::D3d9(_) => None,
        }
    }
}

/// The depth buffer requested by the game.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DepthRequest {
    pub(super) format: D3DFORMAT,
    /// Whether the contents may be discarded (`D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL`).
    pub(super) discard: bool,
}

/// The targets owned by a device.
pub(super) struct Owned {
    /// The render target that the game gets as its back buffer.
    pub(super) rt: IDirect3DSurface9,
    /// The depth buffer. `None` if the game did not request one.
    pub(super) ds: Option<IDirect3DSurface9>,
    /// Draws frames into Direct3D 9's own swap chains. `None` if it could not be created or if a draw has failed.
    /// This is also created on the DXGI rung since the device may be taken off it later.
    pub(super) pass: Option<ScalePass>,
}

/// The back buffer that the game draws into and the depth buffer it requested.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TargetSpec {
    /// The size of the game's framebuffer.
    pub(super) framebuffer: NonEmptySize,
    /// The back buffer's format.
    pub(super) format: D3DFORMAT,
    /// The requested depth buffer. `None` if the game did not request one.
    pub(super) depth: Option<DepthRequest>,
}

/// What a device presents by, as determined by the last accepted creation or reset. The accepted rung is in [`Output`].
#[derive(Clone, Copy)]
pub(super) struct Settled {
    pub(super) targets: TargetSpec,
    pub(super) presentation: Presentation,
}

/// What a device was created with. A reset cannot change these.
#[derive(Clone, Copy)]
pub(super) struct Created {
    /// The adapter's ordinal.
    pub(super) ordinal: u32,
    /// The focus window, which Direct3D presents into if `hDeviceWindow` is null.
    pub(super) focus: HWND,
}

/// Per-device state. Only used on the render thread.
pub(super) struct DeviceState {
    /// The targets from the last creation or reset by the game, and how frames are placed in the current swap chain.
    /// The latter is also updated when the swap chain follows the window and when the presenter fails.
    pub(super) settled: Settled,
    /// The owned targets from the last creation or reset by the game. `None` if that ended on the game's own request
    /// ([`Chain::Original`]). neopatch's own resets keep them, including ones that end on the game's own request.
    pub(super) owned: Option<Owned>,
    /// The parameters that the game passed at the last creation or reset.
    pub(super) requested: D3DPRESENT_PARAMETERS,
    /// The window from the last creation or reset by the game.
    pub(super) window: DeviceWindow,
    pub(super) created: Created,
    /// What shows the device's frames. `None` while [`Output::change`] has taken it out of the state, which is how other
    /// modules use or change it so that nothing is borrowed in the meantime. They can only read its rung, with [`Self::rung`].
    ///
    /// This is dropped after the wrapper's header, so the hidden window outlives the device
    /// unless the game still holds something created on the device (e.g. a texture).
    /// In that case, the device's swap chain is on a destroyed window, but the game can no longer present to it anyway.
    output: Option<Output>,
    pub(super) presents: Presents,
    pub(super) follow: Follow,
}

impl DeviceState {
    /// The state of a new device that shows its frames through `output`. The device has no owned targets yet.
    pub(super) fn new(
        settled: Settled,
        requested: D3DPRESENT_PARAMETERS,
        window: DeviceWindow,
        created: Created,
        output: Output,
    ) -> Self {
        Self {
            settled,
            owned: None,
            requested,
            window,
            created,
            output: Some(output),
            presents: Presents::default(),
            follow: Follow::default(),
        }
    }

    /// The device's rung. Returns `None` if the device is lost or its output is taken.
    pub(super) fn rung(&self) -> Option<Rung> {
        self.output.as_ref()?.rung()
    }

    /// What shows the device's frames.
    ///
    /// # Panics
    ///
    /// Panics if the output is taken.
    #[cfg(test)]
    pub(super) fn output(&self) -> &Output {
        self.output.as_ref().unwrap()
    }

    /// Waits until the GPU has drawn the frame in flight. Returns the presenter's failure on error.
    pub(super) fn wait_drawn(&mut self) -> Result<(), Failure> {
        if let Some(Output::Dxgi { presenter, .. }) = &mut self.output
            && let Some(waited) = presenter.wait_drawn()?
            && let Some(interval) = &mut self.presents.interval
        {
            interval.blocked.add(waited);
        }
        Ok(())
    }

    /// Sends the frame in the owned target to the presenter. It replaces a frame that is still in flight, which is then skipped.
    /// Returns whether the frame was sent, which is `false` if there is no presenter. Returns the presenter's failure on error.
    pub(super) fn send(&mut self, dev: &IDirect3DDevice9Ex) -> Result<bool, Failure> {
        let Some(Output::Dxgi { presenter, .. }) = &mut self.output else {
            return Ok(false);
        };
        let owned = self
            .owned
            .as_ref()
            .expect("the DXGI rung is refused without owned targets");
        let frame = ShownFrame {
            number: self.presents.shown,
            blit_ok: true,
            rung: Rung::Dxgi,
            sent_at: Some(now()),
        };
        let replaced = presenter.send(dev, &owned.rt, frame)?;
        if replaced.is_some()
            && let Some(interval) = &mut self.presents.interval
        {
            interval.skipped += 1;
        }
        Ok(true)
    }

    /// Releases the presenter (along with its frame in flight) and the owned targets.
    pub(super) fn release(state: &mut MainRefCell<Self>) {
        let st = state.get_mut();
        if let Some(output) = &mut st.output {
            output.lose();
        }
        st.owned = None;
    }
}

/// A frame let through by the gate. It was either presented through Direct3D 9 or sent to the presenter.
#[derive(Clone, Copy)]
pub(super) struct ShownFrame {
    /// The number of its present, counting from 1.
    pub(super) number: u64,
    pub(super) blit_ok: bool,
    /// The device's rung at the time of the present.
    pub(super) rung: Rung,
    /// The clock time when the frame was sent to the presenter. `None` if presented through Direct3D 9.
    pub(super) sent_at: Option<i64>,
}

/// Present statistics of a device. Presents are divided into runs, one for each swap chain that the device settles on.
/// A run's first present is logged separately, and no statistics interval spans two runs.
#[derive(Default)]
pub(super) struct Presents {
    /// Number of presents let through by the gate, including ones on a lost device, ones whose present call failed,
    /// and ones whose frame is still in flight or was skipped.
    pub(super) shown: u64,
    /// The current statistics interval. `None` before the run's first present.
    pub(super) interval: Option<Interval>,
    /// The blit stages that have been warned about. Each stage is only warned about once per device.
    pub(super) blit_warned: Vec<&'static str>,
    /// Whether a frame has been shown through a flip-model swap chain on the device's window.
    /// If so, copying swap chains are no longer tried (see [`Chain::ladder`]).
    ///
    /// The window stays this way even after the device is gone.
    /// Tracking this per device is sufficient because a game that restarts destroys its window along with its device.
    pub(super) flip_shown: bool,
}

/// Present statistics within an interval.
pub(super) struct Interval {
    /// The clock time when the interval started. This is when the present before it returned.
    pub(super) since: i64,
    /// The last present in the interval. If there are none yet, then this is the one before it.
    pub(super) last: EndedPresent,
    /// Durations of present calls. Frames skipped or dropped while in flight have none.
    pub(super) time: Tally,
    /// Time from the end of each present call to the end of the next one.
    pub(super) gap: Tally,
    /// Time from each present to the call that showed its frame on the DXGI rung. This is mostly the GPU's work on the game's drawing
    /// unless Direct3D 11 takes longer to be done with the frame before it.
    pub(super) flight_time: Tally,
    /// Time that presents waited for the GPU to draw the previous frame. Presents that found it drawn have none.
    pub(super) blocked: Tally,
    /// Number of frames that were replaced in flight because Direct3D 11 was not done with the last shown frame by the next present.
    /// Frames dropped for other reasons (e.g. a reset) are not counted.
    pub(super) skipped: u32,
}

/// A present call that has returned.
#[derive(Clone, Copy)]
pub(super) struct EndedPresent {
    pub(super) frame: ShownFrame,
    /// The result of the present call.
    pub(super) code: HRESULT,
    /// The clock time when the present call started.
    pub(super) began: i64,
    /// The clock time when it returned.
    pub(super) ended: i64,
}

/// Tracks how a device's swap chain follows its window's client area.
#[derive(Default)]
pub(super) struct Follow {
    /// The size of the window's client area at the last shown present since the game's last reset. `None` if the window had none.
    /// The swap chain only follows a change of this, so a size that is refused is not requested again for every present.
    pub(super) seen: Option<NonEmptySize>,
    /// Durations of resets and resizes that have not been logged yet.
    pub(super) resets: Tally,
}
