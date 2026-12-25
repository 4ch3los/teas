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

#![expect(
	unsafe_code,
	reason = "UIKit views, text fields and sheets are only reachable through objc2's unsafe bindings"
)]

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{
	DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel,
};
use objc2_foundation::{NSArray, NSObject, NSString};
use objc2_ui_kit::{
	NSLayoutConstraint, UIBarButtonItem, UIBarButtonItemStyle, UIBarButtonSystemItem, UIColor,
	UIControlEvents, UIFont, UIFontTextStyleFootnote, UIFontTextStyleSubheadline, UIKeyboardType,
	UILabel, UILayoutConstraintAxis, UIModalPresentationStyle, UINavigationController,
	UISheetPresentationControllerDetent, UIStackView, UIStackViewAlignment,
	UIStackViewDistribution, UITextAutocapitalizationType, UITextAutocorrectionType,
	UITextBorderStyle, UITextContentTypePassword, UITextContentTypeUsername, UITextField,
	UITextFieldDelegate, UITextFieldViewMode, UITextInputTraits, UIView, UIViewController,
};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::{AppWindow, TextEditBridge};

/// How long a finger must hold still before opening the floating edit callout.
const LONG_PRESS_DURATION: Duration = Duration::from_millis(450);
/// Maximum finger drift (logical pt) allowed during a long-press.
const LONG_PRESS_SLOP: f32 = 10.0;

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

/// Present a native UIKit sign-in sheet with real `UITextField`s so iOS AutoFill
/// (1Password, iCloud Keychain) works for myTeamSpeak.
pub(crate) fn present_myteamspeak_sign_in(window: &AppWindow, initial_email: String) {
	use raw_window_handle::HasWindowHandle;
	use slint::winit_030::WinitWindowAccessor;

	let Some(mtm) = MainThreadMarker::new() else { return };

	let presenter: Option<Retained<UIViewController>> = window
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
		.flatten();

	let Some(presenter) = presenter else {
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
