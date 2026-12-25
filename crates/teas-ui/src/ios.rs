//! iOS-specific UIKit integration:
//!
//! 1. **Long-press edit callout**: Slint's `ContextMenuArea` only triggers long-press on
//!    Android, not iOS. Observing raw winit touch events lets a stationary hold open
//!    `TextEditBridge`'s floating Cut/Copy/Paste/Select menu without interfering with
//!    `TextInput` taps or `ScrollView` drags.
//! 2. **Native myTeamSpeak sign-in sheet**: winit's `WinitView` only conforms to
//!    `UIKeyInput` with empty `UITextInputTraits`, so iOS Password AutoFill (1Password,
//!    iCloud Keychain) never activates on Slint text fields. Presenting a native UIKit
//!    sheet with real `UITextField`s tagged `UITextContentTypeUsername` and
//!    `UITextContentTypePassword` (+ `isSecureTextEntry`) enables full one-tap 1Password
//!    AutoFill for both fields.
//! 3. **Native scot media picker & pasteboard**: lets users share photos, videos and files
//!    from Photo Library (`PHPickerViewController`), Camera (`UIImagePickerController`),
//!    Files (`UIDocumentPickerViewController`), or clipboard (`UIPasteboard`) through scot,
//!    converting HEIC / rotated photos to upright JPEG when needed.

#![expect(
	unsafe_code,
	reason = "UIKit views, text fields, pickers and sheets are only reachable through objc2's unsafe bindings"
)]

use std::cell::{Cell, OnceCell, RefCell};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{
	AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class,
	extern_class, extern_conformance, extern_methods, extern_protocol, msg_send, sel,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
	NSArray, NSData, NSDictionary, NSError, NSItemProvider, NSObject, NSString, NSURL,
};
use objc2_photos_ui::{
	PHPickerConfiguration, PHPickerConfigurationAssetRepresentationMode, PHPickerFilter,
	PHPickerResult,
};
use objc2_ui_kit::{
	NSLayoutConstraint, UIAlertAction, UIAlertActionStyle, UIAlertController,
	UIAlertControllerStyle, UIApplication, UIBarButtonItem, UIBarButtonItemStyle,
	UIBarButtonSystemItem, UIColor, UIControlEvents, UIDevice, UIDocumentPickerDelegate,
	UIDocumentPickerViewController, UIFont, UIFontTextStyleFootnote, UIFontTextStyleSubheadline,
	UIGraphicsImageRenderer, UIGraphicsImageRendererContext, UIGraphicsImageRendererFormat,
	UIImage, UIImageOrientation, UIImagePickerController, UIImagePickerControllerDelegate,
	UIImagePickerControllerInfoKey, UIImagePickerControllerMediaType,
	UIImagePickerControllerMediaURL, UIImagePickerControllerOriginalImage,
	UIImagePickerControllerSourceType, UIKeyboardType, UILabel, UILayoutConstraintAxis,
	UIModalPresentationStyle, UINavigationController, UINavigationControllerDelegate, UIPasteboard,
	UIPopoverArrowDirection, UIResponder, UISheetPresentationControllerDetent, UIStackView,
	UIStackViewAlignment, UIStackViewDistribution, UITextAutocapitalizationType,
	UITextAutocorrectionType, UITextBorderStyle, UITextContentTypePassword,
	UITextContentTypeUsername, UITextField, UITextFieldDelegate, UITextFieldViewMode,
	UITextInputTraits, UIView, UIViewController,
};
use objc2_uniform_type_identifiers::{UTTypeFolder, UTTypeImage, UTTypeMovie};
use slint::{ComponentHandle, Timer, TimerMode};
use teas_client::scot;

use crate::scot_ui::{PickedMedia, TempMediaFile, jpg_filename};
use crate::{AppWindow, TextEditBridge};

/// How long a finger must hold still before opening the floating edit callout.
const LONG_PRESS_DURATION: Duration = Duration::from_millis(450);
/// Maximum finger drift (logical pt) allowed during a long-press.
const LONG_PRESS_SLOP: f32 = 10.0;

/// Open a web link in the default browser.
pub(crate) fn open_url(url: &str) {
	let Some(mtm) = MainThreadMarker::new() else { return };
	let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
		tracing::warn!("could not open link: not a valid URL");
		return;
	};
	// SAFETY: an empty dictionary has no options of a wrong type.
	unsafe {
		UIApplication::sharedApplication(mtm).openURL_options_completionHandler(
			&url,
			&NSDictionary::new(),
			None,
		);
	}
}

/// The kind of device, such as `iPhone` or `iPad`. Its own name needs an entitlement.
pub(crate) fn device_model() -> String {
	MainThreadMarker::new()
		.map(|mtm| UIDevice::currentDevice(mtm).model().to_string())
		.unwrap_or_default()
}

struct TouchHold {
	id: u64,
	x: f32,
	y: f32,
	_timer: Timer,
}

/// Observe raw winit touch events on iOS to open the floating text-edit callout on
/// long-press over a focused text input.
pub(crate) fn install_ios_event_handler(window: &AppWindow) {
	use slint::winit_030::{
		EventResult, WinitWindowAccessor,
		winit::event::{TouchPhase, WindowEvent},
	};

	let weak = window.as_weak();
	let hold: Rc<RefCell<Option<TouchHold>>> = Rc::new(RefCell::new(None));
	let active_touches: Rc<Cell<u32>> = Rc::new(Cell::new(0));

	window.window().on_winit_window_event(move |slint_window, event| {
		if let WindowEvent::Touch(touch) = event {
			let scale = slint_window.scale_factor().max(1.0);
			let x = touch.location.x as f32 / scale;
			let y = touch.location.y as f32 / scale;

			match touch.phase {
				TouchPhase::Started => {
					let count = active_touches.get().saturating_add(1);
					active_touches.set(count);
					if count > 1 {
						*hold.borrow_mut() = None;
						return EventResult::Propagate;
					}
					let touch_id = touch.id;
					let timer = Timer::default();
					let weak_win = weak.clone();
					let hold_ref = hold.clone();
					timer.start(TimerMode::SingleShot, LONG_PRESS_DURATION, move || {
						let still_holding =
							hold_ref.borrow().as_ref().is_some_and(|h| h.id == touch_id);
						if !still_holding {
							return;
						}
						if let Some(w) = weak_win.upgrade() {
							let bridge = w.global::<TextEditBridge>();
							if bridge.get_active_count() > 0 {
								bridge.invoke_open_menu(x, y);
							}
						}
					});
					*hold.borrow_mut() = Some(TouchHold { id: touch_id, x, y, _timer: timer });
				}
				TouchPhase::Moved => {
					let cancel = hold.borrow().as_ref().is_some_and(|h| {
						h.id == touch.id && ((x - h.x).hypot(y - h.y) > LONG_PRESS_SLOP)
					});
					if cancel {
						*hold.borrow_mut() = None;
					}
				}
				TouchPhase::Ended | TouchPhase::Cancelled => {
					active_touches.set(active_touches.get().saturating_sub(1));
					if hold.borrow().as_ref().is_some_and(|h| h.id == touch.id) {
						*hold.borrow_mut() = None;
					}
				}
			}
		}
		EventResult::Propagate
	});
}

struct SignInIvars {
	initial_email: RefCell<String>,
	email_field: OnceCell<Retained<UITextField>>,
	password_field: OnceCell<Retained<UITextField>>,
	sign_in_button: OnceCell<Retained<UIBarButtonItem>>,
}

define_class!(
	#[unsafe(super = UIViewController)]
	#[thread_kind = MainThreadOnly]
	#[name = "TeasSignInViewController"]
	#[ivars = SignInIvars]
	struct TeasSignInViewController;

	unsafe impl NSObjectProtocol for TeasSignInViewController {}

	unsafe impl UITextFieldDelegate for TeasSignInViewController {
		#[unsafe(method(textFieldShouldReturn:))]
		fn text_field_should_return(&self, text_field: &UITextField) -> Bool {
			if let Some(email) = self.ivars().email_field.get()
				&& std::ptr::eq(text_field as *const UITextField, Retained::as_ptr(email))
				&& let Some(password) = self.ivars().password_field.get()
			{
				let _ = password.becomeFirstResponder();
				return Bool::NO;
			}
			self.submit_if_ready();
			Bool::NO
		}
	}

	impl TeasSignInViewController {
		#[unsafe(method(viewDidLoad))]
		fn view_did_load(&self) {
			let _: () = unsafe { msg_send![super(self), viewDidLoad] };
			self.build_ui();
		}

		#[unsafe(method(viewDidAppear:))]
		fn view_did_appear(&self, animated: bool) {
			let _: () = unsafe { msg_send![super(self), viewDidAppear: animated] };
			let has_email = !self.ivars().initial_email.borrow().is_empty();
			if has_email {
				if let Some(pw) = self.ivars().password_field.get() {
					let _ = pw.becomeFirstResponder();
				}
			} else if let Some(email) = self.ivars().email_field.get() {
				let _ = email.becomeFirstResponder();
			}
		}

		#[unsafe(method(cancelTapped:))]
		fn cancel_tapped(&self, _sender: Option<&AnyObject>) {
			self.dismissViewControllerAnimated_completion(true, None);
		}

		#[unsafe(method(signInTapped:))]
		fn sign_in_tapped(&self, _sender: Option<&AnyObject>) {
			self.submit_if_ready();
		}

		#[unsafe(method(fieldsChanged:))]
		fn fields_changed(&self, _sender: Option<&AnyObject>) {
			self.update_submit_enabled();
		}
	}
);

impl TeasSignInViewController {
	fn new(mtm: MainThreadMarker, initial_email: String) -> Retained<Self> {
		let this = mtm.alloc().set_ivars(SignInIvars {
			initial_email: RefCell::new(initial_email),
			email_field: OnceCell::new(),
			password_field: OnceCell::new(),
			sign_in_button: OnceCell::new(),
		});
		unsafe {
			msg_send![super(this), initWithNibName: Option::<&NSString>::None, bundle: Option::<&NSObject>::None]
		}
	}

	fn build_ui(&self) {
		let mtm = MainThreadMarker::from(self);
		let Some(view) = self.view() else { return };
		view.setBackgroundColor(Some(&UIColor::systemGroupedBackgroundColor()));

		let nav = self.navigationItem();
		nav.setTitle(Some(&NSString::from_str("myTeamSpeak")));

		let cancel = unsafe {
			UIBarButtonItem::initWithBarButtonSystemItem_target_action(
				mtm.alloc(),
				UIBarButtonSystemItem::Cancel,
				Some(self),
				Some(sel!(cancelTapped:)),
			)
		};
		nav.setLeftBarButtonItem(Some(&cancel));

		let sign_in = unsafe {
			UIBarButtonItem::initWithTitle_style_target_action(
				mtm.alloc(),
				Some(&NSString::from_str("Sign in")),
				UIBarButtonItemStyle::Plain,
				Some(self),
				Some(sel!(signInTapped:)),
			)
		};
		sign_in.setEnabled(false);
		nav.setRightBarButtonItem(Some(&sign_in));
		let _ = self.ivars().sign_in_button.set(sign_in);

		let subtitle = UILabel::new(mtm);
		subtitle.setText(Some(&NSString::from_str(
			"Sign in with your myTeamSpeak account to bring your bookmarks and identities to Teas.",
		)));
		unsafe {
			subtitle.setTextColor(Some(&UIColor::secondaryLabelColor()));
			subtitle.setFont(Some(&UIFont::preferredFontForTextStyle(UIFontTextStyleSubheadline)));
		}
		subtitle.setNumberOfLines(0);

		let email = UITextField::new(mtm);
		email.setPlaceholder(Some(&NSString::from_str("E-mail")));
		email.setBorderStyle(UITextBorderStyle::RoundedRect);
		email.setClearButtonMode(UITextFieldViewMode::WhileEditing);
		email.setKeyboardType(UIKeyboardType::EmailAddress);
		email.setAutocorrectionType(UITextAutocorrectionType::No);
		email.setAutocapitalizationType(UITextAutocapitalizationType::None);
		email.setReturnKeyType(objc2_ui_kit::UIReturnKeyType::Next);
		email.setTextContentType(Some(unsafe { UITextContentTypeUsername }));
		email.setDelegate(Some(ProtocolObject::from_ref(self)));
		let initial = self.ivars().initial_email.borrow();
		if !initial.is_empty() {
			email.setText(Some(&NSString::from_str(&initial)));
		}
		drop(initial);
		unsafe {
			email.addTarget_action_forControlEvents(
				Some(self),
				sel!(fieldsChanged:),
				UIControlEvents::EditingChanged,
			);
		}
		email.setTranslatesAutoresizingMaskIntoConstraints(false);
		let email_height = email.heightAnchor().constraintEqualToConstant(44.0);

		let password = UITextField::new(mtm);
		password.setPlaceholder(Some(&NSString::from_str("Password")));
		password.setBorderStyle(UITextBorderStyle::RoundedRect);
		password.setClearButtonMode(UITextFieldViewMode::WhileEditing);
		password.setSecureTextEntry(true);
		password.setAutocorrectionType(UITextAutocorrectionType::No);
		password.setAutocapitalizationType(UITextAutocapitalizationType::None);
		password.setReturnKeyType(objc2_ui_kit::UIReturnKeyType::Go);
		password.setTextContentType(Some(unsafe { UITextContentTypePassword }));
		password.setDelegate(Some(ProtocolObject::from_ref(self)));
		unsafe {
			password.addTarget_action_forControlEvents(
				Some(self),
				sel!(fieldsChanged:),
				UIControlEvents::EditingChanged,
			);
		}
		password.setTranslatesAutoresizingMaskIntoConstraints(false);
		let password_height = password.heightAnchor().constraintEqualToConstant(44.0);

		let footnote = UILabel::new(mtm);
		footnote.setText(Some(&NSString::from_str(
			"Teas keeps a key derived from the password in the keychain, never the password, and does not change anything in the account.",
		)));
		unsafe {
			footnote.setTextColor(Some(&UIColor::tertiaryLabelColor()));
			footnote.setFont(Some(&UIFont::preferredFontForTextStyle(UIFontTextStyleFootnote)));
		}
		footnote.setNumberOfLines(0);

		let stack = UIStackView::new(mtm);
		stack.setAxis(UILayoutConstraintAxis::Vertical);
		stack.setAlignment(UIStackViewAlignment::Fill);
		stack.setDistribution(UIStackViewDistribution::Fill);
		stack.setSpacing(14.0);
		stack.setTranslatesAutoresizingMaskIntoConstraints(false);
		stack.addArrangedSubview(&subtitle);
		stack.addArrangedSubview(&email);
		stack.addArrangedSubview(&password);
		stack.addArrangedSubview(&footnote);

		view.addSubview(&stack);

		let guide = view.safeAreaLayoutGuide();
		let constraints = NSArray::from_retained_slice(&[
			stack.topAnchor().constraintEqualToAnchor_constant(&guide.topAnchor(), 20.0),
			stack.leadingAnchor().constraintEqualToAnchor_constant(&guide.leadingAnchor(), 20.0),
			stack.trailingAnchor().constraintEqualToAnchor_constant(&guide.trailingAnchor(), -20.0),
			email_height,
			password_height,
		]);
		NSLayoutConstraint::activateConstraints(&constraints, mtm);

		let _ = self.ivars().email_field.set(email);
		let _ = self.ivars().password_field.set(password);
		self.update_submit_enabled();
	}

	fn current_credentials(&self) -> (String, String) {
		let email = self
			.ivars()
			.email_field
			.get()
			.and_then(|f| f.text())
			.map(|s| s.to_string())
			.unwrap_or_default();
		let password = self
			.ivars()
			.password_field
			.get()
			.and_then(|f| f.text())
			.map(|s| s.to_string())
			.unwrap_or_default();
		(email.trim().to_string(), password)
	}

	fn update_submit_enabled(&self) {
		let (email, password) = self.current_credentials();
		if let Some(btn) = self.ivars().sign_in_button.get() {
			btn.setEnabled(!email.is_empty() && !password.is_empty());
		}
	}

	fn submit_if_ready(&self) {
		let (email, password) = self.current_credentials();
		if email.is_empty() || password.is_empty() {
			return;
		}
		self.dismissViewControllerAnimated_completion(true, None);
		let _ = slint::invoke_from_event_loop(move || {
			crate::with_ui(|ui| ui.account_sign_in(email, password));
		});
	}
}

/// Find the topmost presented `UIViewController` on the Slint window.
fn top_view_controller(window: &AppWindow) -> Option<Retained<UIViewController>> {
	use raw_window_handle::HasWindowHandle;
	use slint::winit_030::WinitWindowAccessor;

	window
		.window()
		.with_winit_window(|winit_win| {
			let raw_window_handle::RawWindowHandle::UiKit(handle) =
				winit_win.window_handle().ok()?.as_raw()
			else {
				return None;
			};
			let root = if let Some(vc) = handle.ui_view_controller {
				let vc = unsafe { &*(vc.as_ptr() as *const UIViewController) };
				Some(vc.retain())
			} else {
				let view = unsafe { &*(handle.ui_view.as_ptr() as *const UIView) };
				view.window().and_then(|win| win.rootViewController())
			}?;
			let mut top = root;
			while let Some(next) = top.presentedViewController() {
				top = next;
			}
			Some(top)
		})
		.flatten()
}

/// Present a native UIKit sign-in sheet with real `UITextField`s so iOS AutoFill
/// (1Password, iCloud Keychain) works for myTeamSpeak.
pub(crate) fn present_myteamspeak_sign_in(window: &AppWindow, initial_email: String) {
	let Some(mtm) = MainThreadMarker::new() else { return };
	let Some(presenter) = top_view_controller(window) else {
		tracing::warn!("no UIViewController available to present native myTeamSpeak sign-in sheet");
		return;
	};

	let vc = TeasSignInViewController::new(mtm, initial_email);
	let nav = UINavigationController::initWithRootViewController(mtm.alloc(), &vc);
	nav.setModalPresentationStyle(UIModalPresentationStyle::FormSheet);
	if let Some(sheet) = nav.sheetPresentationController() {
		let detents = NSArray::from_retained_slice(&[
			UISheetPresentationControllerDetent::mediumDetent(mtm),
			UISheetPresentationControllerDetent::largeDetent(mtm),
		]);
		sheet.setDetents(&detents);
		sheet.setPrefersGrabberVisible(true);
	}
	presenter.presentViewController_animated_completion(&nav, true, None);
}

// ---- Native scot media pickers & pasteboard ------------------------------------------------

/// Maximum image file size we will read into memory for HEIC/TIFF -> JPEG transcoding.
const MAX_TRANSCODE_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const JPEG_QUALITY: f64 = 0.9;

static TEMP_PICK_SEQ: AtomicU64 = AtomicU64::new(0);

// `objc2-photos-ui` generates `PHPickerViewController` only for macOS (`NSViewController`).
// On iOS it is a `UIViewController` subclass in `PhotosUI.framework` (already linked by
// `objc2-photos-ui`), so bind its minimal iOS surface directly.
extern_class!(
	#[unsafe(super(UIViewController, UIResponder, NSObject))]
	#[thread_kind = MainThreadOnly]
	#[name = "PHPickerViewController"]
	struct IosPHPickerViewController;
);

extern_conformance!(
	unsafe impl NSObjectProtocol for IosPHPickerViewController {}
);

impl IosPHPickerViewController {
	extern_methods!(
		#[unsafe(method(initWithConfiguration:))]
		#[unsafe(method_family = init)]
		unsafe fn init_with_configuration(
			this: Allocated<Self>,
			configuration: &PHPickerConfiguration,
		) -> Retained<Self>;

		#[unsafe(method(setDelegate:))]
		#[unsafe(method_family = none)]
		unsafe fn set_delegate(
			&self,
			delegate: Option<&ProtocolObject<dyn IosPHPickerViewControllerDelegate>>,
		);
	);
}

extern_protocol!(
	/// Minimal iOS binding for `PHPickerViewControllerDelegate`.
	///
	/// # Safety
	///
	/// Implementors must conform to UIKit's `PHPickerViewControllerDelegate` contract on the
	/// main thread.
	#[allow(clippy::missing_safety_doc)]
	#[name = "PHPickerViewControllerDelegate"]
	unsafe trait IosPHPickerViewControllerDelegate: NSObjectProtocol + MainThreadOnly {
		#[unsafe(method(picker:didFinishPicking:))]
		#[unsafe(method_family = none)]
		fn picker_did_finish_picking(
			&self,
			picker: &IosPHPickerViewController,
			results: &NSArray<PHPickerResult>,
		);
	}
);

thread_local! {
	/// Keeps the delegate alive while a modal picker is presented (UIKit holds delegates weakly).
	static ACTIVE_PICKER_DELEGATE: RefCell<Option<Retained<TeasMediaPickerDelegate>>> =
		const { RefCell::new(None) };
}

fn clear_active_picker_delegate() {
	ACTIVE_PICKER_DELEGATE.with(|slot| *slot.borrow_mut() = None);
}

fn store_active_picker_delegate(mtm: MainThreadMarker) -> Retained<TeasMediaPickerDelegate> {
	let delegate = TeasMediaPickerDelegate::new(mtm);
	ACTIVE_PICKER_DELEGATE.with(|slot| *slot.borrow_mut() = Some(delegate.clone()));
	delegate
}

define_class!(
	#[unsafe(super = NSObject)]
	#[thread_kind = MainThreadOnly]
	#[name = "TeasMediaPickerDelegate"]
	struct TeasMediaPickerDelegate;

	unsafe impl NSObjectProtocol for TeasMediaPickerDelegate {}

	unsafe impl UINavigationControllerDelegate for TeasMediaPickerDelegate {}

	unsafe impl IosPHPickerViewControllerDelegate for TeasMediaPickerDelegate {
		#[unsafe(method(picker:didFinishPicking:))]
		fn picker_did_finish_picking(
			&self,
			picker: &IosPHPickerViewController,
			results: &NSArray<PHPickerResult>,
		) {
			picker.dismissViewControllerAnimated_completion(true, None);
			clear_active_picker_delegate();

			for result in results.iter() {
				let provider = unsafe { result.itemProvider() };
				load_item_provider(&provider);
			}
		}
	}

	unsafe impl UIImagePickerControllerDelegate for TeasMediaPickerDelegate {
		#[unsafe(method(imagePickerController:didFinishPickingMediaWithInfo:))]
		unsafe fn image_picker_controller_did_finish_picking_media_with_info(
			&self,
			picker: &UIImagePickerController,
			info: &NSDictionary<UIImagePickerControllerInfoKey, AnyObject>,
		) {
			picker.dismissViewControllerAnimated_completion(true, None);
			clear_active_picker_delegate();

			let media_type = info
				.objectForKey(unsafe { UIImagePickerControllerMediaType })
				.and_then(|obj| obj.downcast::<NSString>().ok())
				.map(|s| s.to_string())
				.unwrap_or_default();

			if media_type == "public.movie" {
				let url = info
					.objectForKey(unsafe { UIImagePickerControllerMediaURL })
					.and_then(|obj| obj.downcast::<NSURL>().ok());
				let Some(path) = url.as_deref().and_then(nsurl_to_path) else {
					dispatch_pick_error("Could not read the recorded video.".into());
					return;
				};
				let name = url
					.as_deref()
					.and_then(|u| u.lastPathComponent())
					.map(|s| s.to_string())
					.filter(|s| !s.is_empty())
					.unwrap_or_else(|| "video.mov".into());
				std::thread::spawn(move || match prepare_picked_file(&path, name) {
					Ok(media) => dispatch_picked_media(vec![media]),
					Err(why) => dispatch_pick_error(why),
				});
				return;
			}

			let image = info
				.objectForKey(unsafe { UIImagePickerControllerOriginalImage })
				.and_then(|obj| obj.downcast::<UIImage>().ok());
			let Some(image) = image else {
				dispatch_pick_error("Could not read the captured photo.".into());
				return;
			};
			match encode_uiimage_jpeg(&image, JPEG_QUALITY) {
				Some(data) => {
					dispatch_picked_media(vec![PickedMedia::Bytes {
						name: "photo.jpg".into(),
						data,
					}]);
				}
				None => dispatch_pick_error("Could not encode the captured photo.".into()),
			}
		}

		#[unsafe(method(imagePickerControllerDidCancel:))]
		fn image_picker_controller_did_cancel(&self, picker: &UIImagePickerController) {
			picker.dismissViewControllerAnimated_completion(true, None);
			clear_active_picker_delegate();
		}
	}

	unsafe impl UIDocumentPickerDelegate for TeasMediaPickerDelegate {
		#[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
		fn document_picker_did_pick_documents_at_urls(
			&self,
			_controller: &UIDocumentPickerViewController,
			urls: &NSArray<NSURL>,
		) {
			clear_active_picker_delegate();

			// Only the sound pack picker offers folders.
			if let Some(url) = urls.iter().find(|u| u.hasDirectoryPath()) {
				if let Some(folder) = PickedFolder::new(url) {
					crate::with_ui(|ui| ui.import_sound_pack(folder));
				}
				return;
			}

			let mut entries = Vec::with_capacity(urls.len());
			for url in urls.iter() {
				if let Some(path) = nsurl_to_path(&url) {
					let name = url
						.lastPathComponent()
						.map(|s| s.to_string())
						.filter(|s| !s.is_empty())
						.unwrap_or_else(|| "file".into());
					entries.push((path, name));
				}
			}
			if entries.is_empty() {
				return;
			}
			std::thread::spawn(move || {
				let mut ready = Vec::new();
				for (path, name) in entries {
					match prepare_picked_file(&path, name) {
						Ok(media) => ready.push(media),
						Err(why) => dispatch_pick_error(why),
					}
				}
				if !ready.is_empty() {
					dispatch_picked_media(ready);
				}
			});
		}

		#[unsafe(method(documentPickerWasCancelled:))]
		fn document_picker_was_cancelled(&self, _controller: &UIDocumentPickerViewController) {
			clear_active_picker_delegate();
		}
	}
);

impl TeasMediaPickerDelegate {
	fn new(mtm: MainThreadMarker) -> Retained<Self> {
		let this = mtm.alloc().set_ivars(());
		unsafe { msg_send![super(this), init] }
	}
}

/// Present a native iOS action sheet to pick photos, videos, files, or a clipboard image
/// and upload them through scot.
pub(crate) fn present_scot_media_picker(window: &AppWindow) {
	let Some(mtm) = MainThreadMarker::new() else { return };
	let Some(presenter) = top_view_controller(window) else {
		tracing::warn!("no UIViewController available to present media picker");
		return;
	};

	let alert = UIAlertController::alertControllerWithTitle_message_preferredStyle(
		None,
		None,
		UIAlertControllerStyle::ActionSheet,
		mtm,
	);

	// 1. Photo Library (PHPickerViewController — no photo library permission prompt needed).
	let photo_presenter = presenter.clone();
	let photo_handler = RcBlock::new(move |_action: NonNull<UIAlertAction>| {
		let Some(mtm) = MainThreadMarker::new() else { return };
		present_photo_picker(&photo_presenter, mtm);
	});
	let photo_action = UIAlertAction::actionWithTitle_style_handler(
		Some(&NSString::from_str("Photo Library")),
		UIAlertActionStyle::Default,
		Some(&photo_handler),
		mtm,
	);
	alert.addAction(&photo_action);

	// 2. Camera (only when the device actually has a camera, e.g. omitted on Simulator).
	if UIImagePickerController::isSourceTypeAvailable(
		UIImagePickerControllerSourceType::Camera,
		mtm,
	) {
		let camera_presenter = presenter.clone();
		let camera_handler = RcBlock::new(move |_action: NonNull<UIAlertAction>| {
			let Some(mtm) = MainThreadMarker::new() else { return };
			present_camera_picker(&camera_presenter, mtm);
		});
		let camera_action = UIAlertAction::actionWithTitle_style_handler(
			Some(&NSString::from_str("Take Photo or Video")),
			UIAlertActionStyle::Default,
			Some(&camera_handler),
			mtm,
		);
		alert.addAction(&camera_action);
	}

	// 3. Files app (UIDocumentPickerViewController for images and videos).
	let files_presenter = presenter.clone();
	let files_handler = RcBlock::new(move |_action: NonNull<UIAlertAction>| {
		let Some(mtm) = MainThreadMarker::new() else { return };
		present_document_picker(&files_presenter, mtm);
	});
	let files_action = UIAlertAction::actionWithTitle_style_handler(
		Some(&NSString::from_str("Choose Files")),
		UIAlertActionStyle::Default,
		Some(&files_handler),
		mtm,
	);
	alert.addAction(&files_action);

	// 4. Paste Image (only shown when the pasteboard currently holds an image; `hasImages`
	//    checks without triggering the iOS paste permission banner).
	let pasteboard = UIPasteboard::generalPasteboard();
	if unsafe { pasteboard.hasImages() } {
		let paste_handler = RcBlock::new(move |_action: NonNull<UIAlertAction>| {
			if let Some((name, data)) = clipboard_image() {
				dispatch_picked_media(vec![PickedMedia::Bytes { name, data }]);
			} else {
				dispatch_pick_error("Could not read the image from the clipboard.".into());
			}
		});
		let paste_action = UIAlertAction::actionWithTitle_style_handler(
			Some(&NSString::from_str("Paste Image")),
			UIAlertActionStyle::Default,
			Some(&paste_handler),
			mtm,
		);
		alert.addAction(&paste_action);
	}

	let cancel_action = UIAlertAction::actionWithTitle_style_handler(
		Some(&NSString::from_str("Cancel")),
		UIAlertActionStyle::Cancel,
		None,
		mtm,
	);
	alert.addAction(&cancel_action);

	// On iPad, ActionSheet presentation requires a popover anchor.
	if let Some(popover) = alert.popoverPresentationController()
		&& let Some(view) = presenter.view()
	{
		let bounds = view.bounds();
		popover.setSourceView(Some(&view));
		popover.setSourceRect(CGRect::new(
			CGPoint::new(34.0, (bounds.size.height - 60.0).max(0.0)),
			CGSize::new(1.0, 1.0),
		));
		popover.setPermittedArrowDirections(UIPopoverArrowDirection::Down);
	}

	presenter.presentViewController_animated_completion(&alert, true, None);
}

fn present_photo_picker(presenter: &UIViewController, mtm: MainThreadMarker) {
	let config = unsafe { PHPickerConfiguration::new() };
	unsafe {
		config.setPreferredAssetRepresentationMode(
			PHPickerConfigurationAssetRepresentationMode::Compatible,
		);
		config.setSelectionLimit(0);
		let images = PHPickerFilter::imagesFilter();
		let videos = PHPickerFilter::videosFilter();
		let subfilters = NSArray::from_retained_slice(&[images, videos]);
		let filter = PHPickerFilter::anyFilterMatchingSubfilters(&subfilters);
		config.setFilter(Some(&filter));
	}

	let delegate = store_active_picker_delegate(mtm);
	let picker =
		unsafe { IosPHPickerViewController::init_with_configuration(mtm.alloc(), &config) };
	unsafe {
		picker.set_delegate(Some(ProtocolObject::from_ref(&*delegate)));
	}
	presenter.presentViewController_animated_completion(&picker, true, None);
}

fn present_camera_picker(presenter: &UIViewController, mtm: MainThreadMarker) {
	let picker = UIImagePickerController::new(mtm);
	picker.setSourceType(UIImagePickerControllerSourceType::Camera);
	if let Some(available) = UIImagePickerController::availableMediaTypesForSourceType(
		UIImagePickerControllerSourceType::Camera,
		mtm,
	) {
		let wanted: Vec<Retained<NSString>> = available
			.iter()
			.filter(|t| {
				let s = t.to_string();
				s == "public.image" || s == "public.movie"
			})
			.collect();
		if !wanted.is_empty() {
			let types = NSArray::from_retained_slice(&wanted);
			picker.setMediaTypes(&types);
		}
	}
	let delegate = store_active_picker_delegate(mtm);
	let delegate_obj: &AnyObject = &delegate;
	unsafe {
		picker.setDelegate(Some(delegate_obj));
	}
	presenter.presentViewController_animated_completion(&picker, true, None);
}

fn present_document_picker(presenter: &UIViewController, mtm: MainThreadMarker) {
	let types = unsafe { NSArray::from_slice(&[UTTypeImage, UTTypeMovie]) };
	let picker = UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(
		mtm.alloc(),
		&types,
		true,
	);
	picker.setAllowsMultipleSelection(true);
	let delegate = store_active_picker_delegate(mtm);
	picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
	presenter.presentViewController_animated_completion(&picker, true, None);
}

/// Pick a sound pack's folder in the Files app.
pub(crate) fn present_sound_pack_picker(window: &AppWindow) {
	let Some(mtm) = MainThreadMarker::new() else { return };
	let Some(presenter) = top_view_controller(window) else {
		tracing::warn!("no UIViewController available to present the folder picker");
		return;
	};
	let types = unsafe { NSArray::from_slice(&[UTTypeFolder]) };
	let picker = UIDocumentPickerViewController::initForOpeningContentTypes(mtm.alloc(), &types);
	let delegate = store_active_picker_delegate(mtm);
	picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
	presenter.presentViewController_animated_completion(&picker, true, None);
}

/// A folder outside the app's sandbox, readable for as long as this lives.
pub(crate) struct PickedFolder {
	url: Retained<NSURL>,
	path: PathBuf,
	scoped: bool,
}

impl PickedFolder {
	fn new(url: Retained<NSURL>) -> Option<Self> {
		let path = nsurl_to_path(&url)?;
		// SAFETY: balanced by the stop in `drop`.
		let scoped = unsafe { url.startAccessingSecurityScopedResource() };
		Some(Self { url, path, scoped })
	}

	pub(crate) fn path(&self) -> &Path {
		&self.path
	}
}

impl Drop for PickedFolder {
	fn drop(&mut self) {
		if self.scoped {
			// SAFETY: access was started in `new`.
			unsafe { self.url.stopAccessingSecurityScopedResource() };
		}
	}
}

/// Read an image from the iOS pasteboard (`None` when there is no image, without triggering
/// a paste prompt for text-only clipboards).
pub(crate) fn clipboard_image() -> Option<(String, Vec<u8>)> {
	let pb = UIPasteboard::generalPasteboard();
	if !unsafe { pb.hasImages() } {
		return None;
	}
	for (uti, default_name) in [
		("com.compuserve.gif", "image.gif"),
		("public.png", "image.png"),
		("public.jpeg", "image.jpg"),
		("org.webmproject.webp", "image.webp"),
	] {
		if let Some(data) = pb.dataForPasteboardType(&NSString::from_str(uti)) {
			let bytes = data.to_vec();
			if scot::detect_content_type(&bytes).is_some() {
				return Some((default_name.into(), bytes));
			}
		}
	}
	let image = unsafe { pb.image() }?;
	if let Some(jpeg) = encode_uiimage_jpeg(&image, JPEG_QUALITY) {
		return Some(("image.jpg".into(), jpeg));
	}
	image.png_representation().map(|d| ("image.png".into(), d.to_vec()))
}

fn load_item_provider(provider: &NSItemProvider) {
	// Prefer specific scot-supported types first (so GIFs stay animated, PNG screenshots stay
	// lossless, and videos load as movies) before falling back to generic `public.image`.
	const PREFERRED_UTIS: &[&str] = &[
		"com.compuserve.gif",
		"public.movie",
		"public.png",
		"public.jpeg",
		"org.webmproject.webp",
		"public.image",
	];
	let chosen = PREFERRED_UTIS
		.iter()
		.find(|uti| provider.hasItemConformingToTypeIdentifier(&NSString::from_str(uti)));
	let Some(&uti) = chosen else {
		dispatch_pick_error("Selected item is not a supported image or video.".into());
		return;
	};

	let suggested_name = provider.suggestedName().map(|s| s.to_string()).unwrap_or_default();
	let is_movie = uti == "public.movie";
	let handler = RcBlock::new(move |url_ptr: *mut NSURL, err_ptr: *mut NSError| {
		if let Some(err) = unsafe { err_ptr.as_ref() } {
			let desc = err.localizedDescription().to_string();
			dispatch_pick_error(format!("Could not load selected item: {desc}"));
			return;
		}
		let Some(url) = (unsafe { url_ptr.as_ref() }) else {
			dispatch_pick_error("Could not load selected item.".into());
			return;
		};
		let Some(src_path) = nsurl_to_path(url) else {
			dispatch_pick_error("Selected item has no readable file path.".into());
			return;
		};
		// iOS deletes the temporary file at `url` as soon as this completion handler returns,
		// so copy or transcode synchronously here.
		let name = url
			.lastPathComponent()
			.map(|s| s.to_string())
			.filter(|s| !s.is_empty())
			.or_else(|| (!suggested_name.is_empty()).then_some(suggested_name.clone()))
			.unwrap_or_else(|| if is_movie { "video.mov".into() } else { "image".into() });
		match prepare_picked_file(&src_path, name) {
			Ok(media) => dispatch_picked_media(vec![media]),
			Err(why) => dispatch_pick_error(why),
		}
	});
	let _progress = unsafe {
		provider.loadFileRepresentationForTypeIdentifier_completionHandler(
			&NSString::from_str(uti),
			&handler,
		)
	};
}

fn nsurl_to_path(url: &NSURL) -> Option<PathBuf> {
	url.path().map(|p| PathBuf::from(p.to_string()))
}

fn unique_temp_path(display_name: &str) -> PathBuf {
	let seq = TEMP_PICK_SEQ.fetch_add(1, Ordering::Relaxed);
	let ext = Path::new(display_name)
		.extension()
		.and_then(|e| e.to_str())
		.filter(|e| e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
		.unwrap_or("bin");
	std::env::temp_dir().join(format!("teas-scot-pick-{}-{seq}.{ext}", std::process::id()))
}

/// Copy a picked file that scot already accepts, or transcode an iOS image (such as HEIC)
/// into an upright JPEG.
fn prepare_picked_file(src: &Path, display_name: String) -> Result<PickedMedia, String> {
	let mut file =
		std::fs::File::open(src).map_err(|e| format!("Could not read {display_name}: {e}"))?;
	let mut head = [0u8; scot::SNIFF_LEN];
	let n = file.read(&mut head).map_err(|e| format!("Could not read {display_name}: {e}"))?;
	drop(file);

	if scot::detect_content_type(&head[..n]).is_some() {
		let dst = unique_temp_path(&display_name);
		std::fs::copy(src, &dst).map_err(|e| format!("Could not copy {display_name}: {e}"))?;
		return Ok(PickedMedia::TempFile { name: display_name, file: TempMediaFile::new(dst) });
	}

	let meta =
		std::fs::metadata(src).map_err(|e| format!("Could not inspect {display_name}: {e}"))?;
	if meta.len() > MAX_TRANSCODE_IMAGE_BYTES {
		return Err(format!("Could not share {display_name}: unsupported file type"));
	}
	let raw = std::fs::read(src).map_err(|e| format!("Could not read {display_name}: {e}"))?;
	let Some(jpeg) = transcode_image_bytes_to_jpeg(&raw) else {
		return Err(format!("Could not share {display_name}: unsupported file type"));
	};
	Ok(PickedMedia::Bytes { name: jpg_filename(&display_name), data: jpeg })
}

fn transcode_image_bytes_to_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
	let data = NSData::with_bytes(bytes);
	let image = UIImage::initWithData(UIImage::alloc(), &data)?;
	encode_uiimage_jpeg(&image, JPEG_QUALITY)
}

/// Encode `image` to JPEG, baking any non-up EXIF orientation into upright pixels so
/// portrait iPhone photos never render sideways.
fn encode_uiimage_jpeg(image: &UIImage, quality: f64) -> Option<Vec<u8>> {
	if unsafe { image.imageOrientation() } == UIImageOrientation::Up {
		return image.jpeg_representation(quality).map(|d| d.to_vec()).filter(|v| !v.is_empty());
	}
	let size = unsafe { image.size() };
	if size.width <= 0.0 || size.height <= 0.0 {
		return image.jpeg_representation(quality).map(|d| d.to_vec()).filter(|v| !v.is_empty());
	}
	let format = UIGraphicsImageRendererFormat::preferredFormat();
	format.setScale(unsafe { image.scale() });
	let renderer = UIGraphicsImageRenderer::initWithSize_format(
		UIGraphicsImageRenderer::alloc(),
		size,
		&format,
	);
	let rect = CGRect::new(CGPoint::new(0.0, 0.0), size);
	let owned = image.retain();
	let block = RcBlock::new(move |_ctx: NonNull<UIGraphicsImageRendererContext>| {
		owned.drawInRect(rect);
	});
	let data = unsafe {
		renderer.JPEGDataWithCompressionQuality_actions(quality, RcBlock::as_ptr(&block))
	};
	let bytes = data.to_vec();
	(!bytes.is_empty()).then_some(bytes)
}

fn dispatch_picked_media(items: Vec<PickedMedia>) {
	let _ = slint::invoke_from_event_loop(move || {
		crate::with_ui(|ui| ui.upload_picked_media(items));
	});
}

fn dispatch_pick_error(message: String) {
	tracing::warn!(%message, "iOS media pick failed");
	let _ = slint::invoke_from_event_loop(move || {
		crate::with_ui(|ui| ui.report_media_pick_error(message));
	});
}
