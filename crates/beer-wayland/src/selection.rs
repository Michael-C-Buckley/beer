//! Seat-local clipboard and primary selection offers and transfers.

mod transfer;

use std::{
  mem,
  sync::{Arc, OnceLock},
};

use beer_window::WindowId;
use misstep::ResultExt as _;
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  delegate_noop,
  event_created_child,
  globals::GlobalList,
  protocol::{
    wl_data_device::{
      self as clipboard_device,
      WlDataDevice as ClipboardDevice,
    },
    wl_data_device_manager as clipboard,
    wl_data_offer::{self as clipboard_offer, WlDataOffer as ClipboardOffer},
    wl_data_source::{
      self as clipboard_source,
      WlDataSource as ClipboardSource,
    },
    wl_seat::WlSeat,
  },
};
use wayland_protocols::wp::primary_selection::zv1::client::{
  zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1 as PrimarySelectionGlobal,
  zwp_primary_selection_device_v1::{
    self as primary_device,
    ZwpPrimarySelectionDeviceV1 as PrimaryDevice,
  },
  zwp_primary_selection_offer_v1::{
    self as primary_offer,
    ZwpPrimarySelectionOfferV1 as PrimarySelectionOffer,
  },
  zwp_primary_selection_source_v1::{
    self as primary_source,
    ZwpPrimarySelectionSourceV1 as PrimarySelectionSource,
  },
};

use self::transfer::{receive_paste, send_selection};
use crate::{
  run::bind_global,
  state::{Platform, WaylandState},
};

type ClipboardGlobal = clipboard::WlDataDeviceManager;

const TEXT_MIMES: &[&str] = &[
  "text/plain;charset=utf-8",
  "text/plain;charset=UTF-8",
  "UTF8_STRING",
  "STRING",
  "text/plain",
  "TEXT",
];

pub struct SelectionProtocols {
  clipboard: ClipboardGlobal,
  primary:   Option<PrimarySelectionGlobal>,
}

impl SelectionProtocols {
  pub(crate) fn bind(
    globals: &GlobalList,
    qh: &QueueHandle<WaylandState>,
  ) -> misstep::Result<Self> {
    Ok(Self {
      clipboard: globals
        .bind(qh, 1..=3, ())
        .context("wl_data_device_manager not available")?,
      primary:   bind_global(globals, qh),
    })
  }
}

#[derive(Debug)]
pub struct SeatClipboard {
  device:          ClipboardDevice,
  pending_offers:  Vec<ClipboardOffer>,
  drag_offer:      Option<ClipboardOffer>,
  selection_offer: Option<ClipboardOffer>,
  source:          Option<ClipboardSource>,
  primary:         Option<PrimarySelection>,
}

#[derive(Debug)]
struct PrimarySelection {
  device:          PrimaryDevice,
  pending_offer:   Option<PrimarySelectionOffer>,
  selection_offer: Option<PrimarySelectionOffer>,
  source:          Option<PrimarySelectionSource>,
}

impl SeatClipboard {
  pub(crate) fn new(platform: &Platform, seat: &WlSeat) -> Self {
    let protocols = &platform.selections;
    let queue = &platform.qh;
    let device = protocols.clipboard.get_data_device(seat, queue, ());
    let primary = protocols.primary.as_ref().map(|manager| {
      PrimarySelection {
        device:          manager.get_device(seat, queue, ()),
        pending_offer:   None,
        selection_offer: None,
        source:          None,
      }
    });

    Self {
      device,
      pending_offers: Vec::new(),
      drag_offer: None,
      selection_offer: None,
      source: None,
      primary,
    }
  }

  pub(crate) fn destroy(self) {
    // Dropping the local proxies does not destroy their server-side objects.
    for offer in self
      .pending_offers
      .into_iter()
      .chain(self.selection_offer)
      .chain(self.drag_offer)
    {
      offer.destroy();
    }

    if let Some(source) = self.source {
      source.destroy();
    }

    if let Some(primary) = self.primary {
      primary.destroy();
    }

    if self.device.version() >= clipboard_device::REQ_RELEASE_SINCE {
      self.device.release();
    }
  }

  fn handle_device_event(&mut self, event: clipboard_device::Event) {
    use clipboard_device::Event;

    match event {
      Event::DataOffer { id } => {
        // The offer's role is not known until Selection or Enter names it.
        self.pending_offers.push(id);
      },
      Event::Selection { id } => {
        let offer = self.take_pending_offer(id);
        if let Some(previous) = mem::replace(&mut self.selection_offer, offer) {
          previous.destroy();
        }
      },
      Event::Enter { serial, id, .. } => {
        let offer = self.take_pending_offer(id);
        if let Some(offer) = &offer {
          // Reject DnD, but retain the offer until the drag ends.
          offer.accept(serial, None);
        }

        if let Some(previous) = mem::replace(&mut self.drag_offer, offer) {
          previous.destroy();
        }
      },
      Event::Leave | Event::Drop => {
        if let Some(offer) = self.drag_offer.take() {
          offer.destroy();
        }
      },
      _ => {},
    }
  }

  fn take_pending_offer(
    &mut self,
    announced_offer: Option<ClipboardOffer>,
  ) -> Option<ClipboardOffer> {
    let announced_offer = announced_offer?;
    let index = self
      .pending_offers
      .iter()
      .position(|offer| offer == &announced_offer)?;
    Some(self.pending_offers.swap_remove(index))
  }
}

impl PrimarySelection {
  fn destroy(self) {
    for offer in self.pending_offer.into_iter().chain(self.selection_offer) {
      offer.destroy();
    }
    if let Some(source) = self.source {
      source.destroy();
    }

    self.device.destroy();
  }

  fn handle_device_event(&mut self, event: primary_device::Event) {
    use primary_device::Event;

    match event {
      Event::DataOffer { offer } => {
        if let Some(previous) = self.pending_offer.replace(offer) {
          previous.destroy();
        }
      },
      Event::Selection { id } => {
        if let Some(previous) = self.selection_offer.take() {
          previous.destroy();
        }

        let Some(offer) = self.pending_offer.take() else {
          return;
        };
        if id.as_ref() == Some(&offer) {
          self.selection_offer = Some(offer);
        } else {
          offer.destroy();
        }
      },
      _ => {},
    }
  }
}

impl Platform {
  pub(crate) fn set_selection(&mut self, text: String, primary: bool) {
    let Some(seat_name) = self.active_seat else {
      return;
    };
    let Some(seat) = self.seats.iter_mut().find(|seat| seat.name == seat_name)
    else {
      return;
    };
    let Some(serial) = seat.serial else {
      return;
    };
    let clipboard = &mut seat.clipboard;

    // Snapshot the text in the source itself, not in the active seat or app.
    // A Send event or its pipe can outlive a subsequent claim.
    if primary {
      let (Some(manager), Some(selection)) =
        (&self.selections.primary, &mut clipboard.primary)
      else {
        return;
      };
      let source = manager.create_source(&self.qh, Arc::new(text));
      for &mime in TEXT_MIMES {
        source.offer(mime.to_owned());
      }

      selection.device.set_selection(Some(&source), serial);
      if let Some(previous) = selection.source.replace(source) {
        previous.destroy();
      }
    } else {
      let source = self
        .selections
        .clipboard
        .create_data_source(&self.qh, Arc::new(text));
      for &mime in TEXT_MIMES {
        source.offer(mime.to_owned());
      }

      clipboard.device.set_selection(Some(&source), serial);
      if let Some(previous) = clipboard.source.replace(source) {
        previous.destroy();
      }
    }
  }

  pub(crate) fn paste_selection(&self, id: WindowId, primary: bool) {
    let Some(seat_name) = self.active_seat else {
      return;
    };
    let Some(seat) = self.seats.iter().find(|seat| seat.name == seat_name)
    else {
      return;
    };

    let loop_handle = &self.loop_handle;
    if primary {
      let offer = seat
        .clipboard
        .primary
        .as_ref()
        .and_then(|selection| selection.selection_offer.as_ref());
      if let Some(offer) = offer
        && let Some(mime) = offer_mime(offer)
      {
        receive_paste(loop_handle, id, primary, |fd| {
          offer.receive(mime.to_owned(), fd);
        });
      }
    } else if let Some(offer) = &seat.clipboard.selection_offer
      && let Some(mime) = offer_mime(offer)
    {
      receive_paste(loop_handle, id, primary, |fd| {
        offer.receive(mime.to_owned(), fd);
      });
    }
  }
}

// MIME announcements target the offer proxy, not the device. Keep its first
// supported MIME so it is available when the device names the offer.
#[derive(Default)]
struct OfferMime(OnceLock<&'static str>);

impl OfferMime {
  fn advertise(&self, mime: &str) {
    if let Some(&supported) = TEXT_MIMES.iter().find(|&&kind| kind == mime) {
      let _ = self.0.set(supported);
    }
  }
}

fn offer_mime(offer: &impl Proxy) -> Option<&'static str> {
  offer.data::<OfferMime>()?.0.get().copied()
}

delegate_noop!(WaylandState: ignore ClipboardGlobal);
delegate_noop!(WaylandState: ignore PrimarySelectionGlobal);

impl Dispatch<ClipboardDevice, ()> for WaylandState {
  event_created_child!(WaylandState, ClipboardDevice, [
    clipboard_device::EVT_DATA_OFFER_OPCODE =>
      (ClipboardOffer, OfferMime::default())
  ]);

  fn event(
    state: &mut Self,
    device: &ClipboardDevice,
    event: clipboard_device::Event,
    (): &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(clipboard) = state
      .plat
      .seats
      .iter_mut()
      .map(|seat| &mut seat.clipboard)
      .find(|clipboard| &clipboard.device == device)
    else {
      // A queued offer can arrive after the seat has been removed.
      if let clipboard_device::Event::DataOffer { id } = event {
        id.destroy();
      }
      return;
    };

    clipboard.handle_device_event(event);
  }
}

impl Dispatch<PrimaryDevice, ()> for WaylandState {
  event_created_child!(WaylandState, PrimaryDevice, [
    primary_device::EVT_DATA_OFFER_OPCODE =>
      (PrimarySelectionOffer, OfferMime::default())
  ]);

  fn event(
    state: &mut Self,
    device: &PrimaryDevice,
    event: primary_device::Event,
    (): &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(primary) = state
      .plat
      .seats
      .iter_mut()
      .filter_map(|seat| seat.clipboard.primary.as_mut())
      .find(|primary| &primary.device == device)
    else {
      if let primary_device::Event::DataOffer { offer } = event {
        offer.destroy();
      }
      return;
    };

    primary.handle_device_event(event);
  }
}

impl Dispatch<ClipboardOffer, OfferMime> for WaylandState {
  fn event(
    _: &mut Self,
    _: &ClipboardOffer,
    event: clipboard_offer::Event,
    data: &OfferMime,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    if let clipboard_offer::Event::Offer { mime_type } = event {
      data.advertise(&mime_type);
    }
  }
}

impl Dispatch<PrimarySelectionOffer, OfferMime> for WaylandState {
  fn event(
    _: &mut Self,
    _: &PrimarySelectionOffer,
    event: primary_offer::Event,
    data: &OfferMime,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    if let primary_offer::Event::Offer { mime_type } = event {
      data.advertise(&mime_type);
    }
  }
}

impl Dispatch<ClipboardSource, Arc<String>> for WaylandState {
  fn event(
    state: &mut Self,
    source: &ClipboardSource,
    event: clipboard_source::Event,
    text: &Arc<String>,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    use clipboard_source::Event;

    match event {
      Event::Send { fd, .. } => {
        send_selection(&state.plat.loop_handle, Arc::clone(text), fd);
      },
      Event::Cancelled => {
        let cancelled = state.plat.seats.iter_mut().find_map(|seat| {
          seat.clipboard.source.take_if(|owned| owned == source)
        });
        if let Some(cancelled) = cancelled {
          cancelled.destroy();
        }
      },
      _ => {},
    }
  }
}

impl Dispatch<PrimarySelectionSource, Arc<String>> for WaylandState {
  fn event(
    state: &mut Self,
    source: &PrimarySelectionSource,
    event: primary_source::Event,
    text: &Arc<String>,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    use primary_source::Event;

    match event {
      Event::Send { fd, .. } => {
        send_selection(&state.plat.loop_handle, Arc::clone(text), fd);
      },
      Event::Cancelled => {
        let cancelled = state
          .plat
          .seats
          .iter_mut()
          .filter_map(|seat| seat.clipboard.primary.as_mut())
          .find_map(|primary| primary.source.take_if(|owned| owned == source));
        if let Some(cancelled) = cancelled {
          cancelled.destroy();
        }
      },
      _ => {},
    }
  }
}

#[cfg(test)]
mod tests {
  use super::OfferMime;

  #[test]
  fn selection_uses_first_supported_mime() {
    let mime = OfferMime::default();
    mime.advertise("image/png");
    assert_eq!(mime.0.get(), None);
    mime.advertise("UTF8_STRING");
    mime.advertise("text/plain;charset=utf-8");
    assert_eq!(mime.0.get(), Some(&"UTF8_STRING"));
  }
}
