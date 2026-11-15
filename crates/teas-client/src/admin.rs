//! Commands that change the server: channels, and our own description and avatar.

use std::borrow::Cow;

use base64::Engine;
use md5::Digest;
use tsclientlib::ChannelId;
use tsclientlib::messages::c2s;

use crate::action::ChannelProperties;
use crate::state::ChannelLifetime;

/// What the server wants in `channel_password`: base64 of the password's SHA-1, as the
/// official client sends it (ServerQuery takes it in plain text instead).
pub(crate) fn hash_password(password: &str) -> String {
	base64::engine::general_purpose::STANDARD.encode(sha1::Sha1::digest(password.as_bytes()))
}

/// The value of `client_flag_avatar`: the MD5 of the image as lower-case hex.
pub(crate) fn avatar_hash(image: &[u8]) -> String {
	md5::Md5::digest(image).iter().map(|b| format!("{b:02x}")).collect()
}

/// The flags `channel_flag_permanent` and `channel_flag_semi_permanent` for a lifetime.
fn lifetime_flags(lifetime: Option<ChannelLifetime>) -> (Option<bool>, Option<bool>) {
	match lifetime {
		None => (None, None),
		Some(ChannelLifetime::Permanent) => (Some(true), Some(false)),
		Some(ChannelLifetime::SemiPermanent) => (Some(false), Some(true)),
		Some(ChannelLifetime::Temporary) => (Some(false), Some(false)),
	}
}

/// `channel_flag_maxclients_unlimited` and `channel_maxclients`.
fn max_clients(max: Option<Option<u32>>) -> (Option<bool>, Option<i32>) {
	match max {
		None => (None, None),
		Some(None) => (Some(true), None),
		Some(Some(n)) => (Some(false), Some(n.min(i32::MAX as u32) as i32)),
	}
}

/// `channel_flag_password` and the hashed `channel_password`; an empty password removes it.
fn password(password: Option<&str>) -> (Option<bool>, Option<Cow<'static, str>>) {
	match password {
		None => (None, None),
		Some("") => (Some(false), Some("".into())),
		Some(p) => (Some(true), Some(hash_password(p).into())),
	}
}

pub(crate) fn create_part(
	parent: u64,
	after: Option<u64>,
	p: &ChannelProperties,
) -> c2s::OutChannelCreatePart<'_> {
	let (is_permanent, is_semi_permanent) = lifetime_flags(p.lifetime);
	let (is_max_clients_unlimited, max_clients) = max_clients(p.max_clients);
	let (has_password, password) = password(p.password.as_deref().filter(|p| !p.is_empty()));
	c2s::OutChannelCreatePart {
		parent_id: (parent != 0).then_some(ChannelId(parent)),
		name: p.name.as_deref().unwrap_or_default().into(),
		topic: p.topic.as_deref().filter(|t| !t.is_empty()).map(Into::into),
		description: p.description.as_deref().filter(|d| !d.is_empty()).map(Into::into),
		password,
		codec: None,
		codec_quality: p.codec_quality,
		max_clients,
		max_family_clients: None,
		order: after.map(ChannelId),
		has_password,
		is_unencrypted: None,
		delete_delay: None,
		is_max_clients_unlimited,
		is_max_family_clients_unlimited: None,
		inherits_max_family_clients: None,
		phonetic_name: None,
		is_permanent,
		is_semi_permanent,
		is_default: p.is_default.filter(|d| *d),
	}
}

pub(crate) fn edit_part(channel: u64, p: &ChannelProperties) -> c2s::OutChannelEditPart<'_> {
	let (is_permanent, is_semi_permanent) = lifetime_flags(p.lifetime);
	let (is_max_clients_unlimited, max_clients) = max_clients(p.max_clients);
	let (has_password, password) = password(p.password.as_deref());
	c2s::OutChannelEditPart {
		channel_id: ChannelId(channel),
		order: None,
		name: p.name.as_deref().map(Into::into),
		topic: p.topic.as_deref().map(Into::into),
		is_default: p.is_default.filter(|d| *d),
		has_password,
		password,
		is_permanent,
		is_semi_permanent,
		codec: None,
		codec_quality: p.codec_quality,
		needed_talk_power: p.needed_talk_power,
		max_clients,
		max_family_clients: None,
		codec_latency_factor: None,
		is_unencrypted: None,
		delete_delay: None,
		is_max_clients_unlimited,
		is_max_family_clients_unlimited: None,
		inherits_max_family_clients: None,
		phonetic_name: None,
		description: p.description.as_deref().map(Into::into),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::state::ChannelInfo;

	#[test]
	fn hashes() {
		// echo -n secret | openssl sha1 -binary | base64
		assert_eq!(hash_password("secret"), "5en6G6MezRroT3XKqkdPOmY/BfQ=");
		// echo -n abc | md5
		assert_eq!(avatar_hash(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
	}

	#[test]
	fn only_changes_are_sent() {
		let current = ChannelInfo {
			name: "Talk".into(),
			topic: "chat".into(),
			description: Some("old".into()),
			max_clients: Some(5),
			codec_quality: Some(6),
			..Default::default()
		};
		let all = ChannelProperties {
			name: Some("Talk".into()),
			topic: Some("games".into()),
			description: Some("old".into()),
			password: Some(String::new()),
			lifetime: Some(ChannelLifetime::Permanent),
			is_default: Some(false),
			max_clients: Some(None),
			codec_quality: Some(6),
			needed_talk_power: Some(0),
		};
		let changes = all.changes_from(&current);
		assert_eq!(
			changes,
			ChannelProperties {
				topic: Some("games".into()),
				max_clients: Some(None),
				..Default::default()
			}
		);
		// A description not yet loaded is sent whenever the editor has one.
		let unknown = ChannelInfo { description: None, ..current.clone() };
		assert_eq!(all.changes_from(&unknown).description.as_deref(), Some("old"));
		// The same values again: nothing to send.
		let same = ChannelProperties { name: Some("Talk".into()), ..Default::default() };
		assert!(same.changes_from(&current).is_empty());
	}

	#[test]
	fn parts_carry_flags() {
		let p = ChannelProperties {
			name: Some("Games".into()),
			password: Some("pw".into()),
			lifetime: Some(ChannelLifetime::SemiPermanent),
			max_clients: Some(Some(8)),
			..Default::default()
		};
		let c = create_part(4, Some(9), &p);
		assert_eq!(c.parent_id, Some(ChannelId(4)));
		assert_eq!(c.order, Some(ChannelId(9)));
		assert_eq!((c.is_permanent, c.is_semi_permanent), (Some(false), Some(true)));
		assert_eq!((c.is_max_clients_unlimited, c.max_clients), (Some(false), Some(8)));
		assert_eq!(c.has_password, Some(true));
		assert_eq!(c.password.as_deref(), Some(hash_password("pw").as_str()));
		assert_eq!(create_part(0, None, &p).parent_id, None);

		let remove = ChannelProperties { password: Some(String::new()), ..Default::default() };
		let e = edit_part(3, &remove);
		assert_eq!(e.has_password, Some(false));
		assert_eq!(e.password.as_deref(), Some(""));
		assert_eq!(e.name, None);
		let temp =
			ChannelProperties { lifetime: Some(ChannelLifetime::Temporary), ..Default::default() };
		let e = edit_part(3, &temp);
		assert_eq!((e.is_permanent, e.is_semi_permanent), (Some(false), Some(false)));
	}
}
