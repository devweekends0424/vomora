//! Automatic output is an utterance-start decision. The caller must pin the result.
pub(super) fn allows_automatic_transport(transport: [u8; 4], exclude_builtin: bool) -> bool {
    !exclude_builtin || &transport != b"bltn"
}

pub(super) fn fallback_priority(transport: [u8; 4]) -> Option<u8> {
    match &transport {
        b"bltn" => Some(0), // Built-in speakers/headphone jack.
        b"usb " | b"pci " | b"1394" | b"thun" => Some(1),
        _ => None, // Unknown, virtual, aggregate, wireless, etc.
    }
}

/// A user-selected system default may be wireless, display audio or virtual.
/// Only enumerated alternatives go through this stricter transport policy.
pub(super) fn implicit_fallback_priority(
    transport: [u8; 4], exclude_builtin: bool,
) -> Option<u8> {
    if !allows_automatic_transport(transport, exclude_builtin) {
        return None;
    }
    fallback_priority(transport)
}

pub(super) fn first_configurable<T, R>(
    mut candidates: Vec<(u8, String, T)>,
    preferred_wired: &[String],
    mut preflight: impl FnMut(T) -> Option<R>,
) -> Option<R> {
    let rank = |tier, id: &str| {
        if tier == 1 {
            preferred_wired.iter().position(|preferred| preferred == id).unwrap_or(usize::MAX)
        } else {
            usize::MAX
        }
    };
    candidates.sort_by(|a, b| {
        (a.0, rank(a.0, &a.1), &a.1).cmp(&(b.0, rank(b.0, &b.1), &b.1))
    });
    candidates.into_iter().find_map(|(_, _, candidate)| preflight(candidate))
}

#[cfg(test)]
pub(super) fn resolve<T, E>(
    explicit: Option<&str>,
    fixed: impl FnOnce(&str) -> Result<T, E>,
    system_default: impl FnOnce() -> Result<T, E>,
    fallback: impl FnOnce() -> Option<T>,
) -> Result<T, E> {
    resolve_with_primary_error(explicit, fixed, system_default, |_| fallback())
}

pub(super) fn resolve_with_primary_error<T, E>(
    explicit: Option<&str>,
    fixed: impl FnOnce(&str) -> Result<T, E>,
    system_default: impl FnOnce() -> Result<T, E>,
    fallback: impl FnOnce(&E) -> Option<T>,
) -> Result<T, E> {
    if let Some(uid) = explicit {
        return fixed(uid);
    }
    system_default().or_else(|primary_error| fallback(&primary_error).ok_or(primary_error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_pick_never_falls_back_even_if_unavailable() {
        let route = resolve(
            Some("pinned"),
            |uid| {
                assert_eq!(uid, "pinned");
                Err::<&str, _>("unavailable")
            },
            || panic!("must not check default"),
            || panic!("must not check fallback"),
        );
        assert_eq!(route, Err("unavailable"));
    }

    #[test]
    fn automatic_prefers_a_usable_default_including_bluetooth() {
        let route = resolve(
            None,
            |_| panic!("no explicit route"),
            || Ok::<_, &str>("bluetooth"),
            || panic!("must not check fallback"),
        );
        assert_eq!(route, Ok("bluetooth"));
    }

    #[test]
    fn automatic_falls_back_when_default_is_empty_unavailable_or_disconnected() {
        for reason in ["battery zero", "disconnected", "default unavailable"] {
            assert_eq!(
                resolve(None, |_| panic!(), || Err(reason), || Some("built-in")),
                Ok("built-in")
            );
            assert_eq!(
                resolve::<&str, _>(None, |_| panic!(), || Err(reason), || None),
                Err(reason)
            );
        }
    }

    #[test]
    fn automatic_exclusion_rejects_builtin_default_and_fallback_but_not_fixed() {
        let preflight = |transport, exclude_builtin| {
            allows_automatic_transport(transport, exclude_builtin)
                .then_some(transport)
                .ok_or("output excluded")
        };
        assert_eq!(preflight(*b"bltn", false), Ok(*b"bltn"));
        assert_eq!(
            resolve(None, |_| panic!(), || preflight(*b"bltn", true), || {
                [*b"bltn"].into_iter().find_map(|t| preflight(t, true).ok())
            }),
            Err("output excluded")
        );
        assert_eq!(
            resolve(None, |_| panic!(), || preflight(*b"bltn", true), || {
                [*b"bltn", *b"usb "].into_iter().find_map(|t| preflight(t, true).ok())
            }),
            Ok(*b"usb ")
        );
        assert_eq!(
            resolve(Some("built-in"), |_| Ok::<_, &str>(*b"bltn"), || panic!(), || panic!()),
            Ok(*b"bltn")
        );
    }

    #[test]
    fn reconcile_v0003_wired_user_reorder_is_fallback_only_and_survives_removal() {
        let mut order = vec!["usb-a".to_owned(), "usb-b".to_owned()];
        let candidates = |both| {
            let mut ids = vec![(1, "usb-a".to_owned(), "usb-a")];
            if both { ids.push((1, "usb-b".to_owned(), "usb-b")); }
            ids
        };
        let choose = |order: &[String], both| first_configurable(candidates(both), order, Some);
        assert_eq!(choose(&order,true), Some("usb-a"));
        order.swap(0,1);
        assert_eq!(choose(&order,true), Some("usb-b"));
        assert_eq!(choose(&order,false), Some("usb-a"));
        assert_eq!(choose(&order,true), Some("usb-b"));
        assert_eq!(resolve(Some("usb-a"), |uid| Ok::<_, &str>(uid.to_owned()),
            || panic!("fixed does not inspect default"), || panic!("fixed does not use reorder")), Ok("usb-a".to_owned()));
        assert_eq!(resolve(None, |_| panic!("automatic"), || Ok::<_, &str>("healthy default"),
            || panic!("healthy default precedes wired order")), Ok("healthy default"));
    }

    #[test]
    fn wired_order_follows_uid_when_same_name_outputs_disappear_and_return() {
        let order = vec!["usb-b".to_owned(), "usb-a".to_owned()];
        // Device label and inventory position carry no identity. A changed
        // USB UID is intentionally a new device even with the same label.
        let choose = |devices: &[(u8, &'static str, bool)]| {
            first_configurable(
                devices.iter().map(|&(tier, id, ok)| (tier, id.to_owned(), (id, ok, "USB DAC"))).collect(),
                &order,
                |(id, ok, _same_label)| ok.then_some(id),
            )
        };
        assert_eq!(choose(&[(1, "usb-a", true), (1, "usb-b", true)]), Some("usb-b"));
        assert_eq!(choose(&[(1, "usb-b", true), (1, "usb-a", true)]), Some("usb-b"));
        assert_eq!(choose(&[(1, "usb-a", true)]), Some("usb-a"));
        assert_eq!(choose(&[(1, "usb-a", true), (1, "usb-b", true)]), Some("usb-b"));
        assert_eq!(choose(&[(1, "usb-00-new", true), (1, "usb-a", true)]), Some("usb-a"));
        assert_eq!(choose(&[(1, "usb-b", false), (1, "usb-a", true)]), Some("usb-a"));
        assert_eq!(choose(&[(1, "usb-b", true), (0, "internal", true)]), Some("internal"));
        assert_eq!(choose(&[(1, "usb-b", false)]), None);
        assert_eq!(resolve(Some("usb-a"), |id| Ok::<_, &str>(id.to_owned()), || panic!(), || panic!()), Ok("usb-a".to_owned()));
        assert_eq!(resolve(None, |_| panic!(), || Ok::<_, &str>("healthy default"), || panic!()), Ok("healthy default"));
    }

    #[test]
    fn unconfigurable_higher_tier_is_skipped_then_one_healthy_device_is_pinned() {
        let mut seen = Vec::new();
        let route = first_configurable(
            vec![(1, "usb-c".into(), ("usb-c", true)), (1, "usb-b".into(), ("usb-b", true)), (0, "internal".into(), ("internal", false))],
            &["usb-b".into()],
            |(id, ok)| { seen.push(id); ok.then_some(id) },
        );
        assert_eq!(route, Some("usb-b"));
        assert_eq!(seen, ["internal", "usb-b"]);
    }

    #[test]
    fn reconcile_v0044_default_switch_applies_only_to_next_turn() {
        let default = std::cell::Cell::new("A");
        let pick = || resolve(None, |_| panic!("no fixed route"), || Ok::<_, &str>(default.get()), || panic!("healthy default"));
        let first = pick().unwrap();
        default.set("B"); // mock settings change while A is preparing.
        let mut delivered = vec![("first",first)];
        assert_eq!(delivered, [("first","A")]);
        let second = pick().unwrap();
        delivered.push(("second",second));
        assert_eq!(delivered,[("first","A"),("second","B")]);
    }

    #[test]
    fn fallback_candidate_permutations_choose_the_same_endpoint() {
        let devices = [(0, "built-in", false), (1, "usb-b", true), (1, "usb-a", true)];
        for i in 0..3 {
            for j in 0..3 {
                if i == j { continue; }
                let k = 3 - i - j;
                let candidate = |index: usize| {
                    let (tier, id, ready) = devices[index];
                    (tier, id.to_owned(), (id, ready))
                };
                for (saved, expected) in [(vec![], "usb-a"), (vec!["usb-b".to_owned()], "usb-b")] {
                    let actual = first_configurable(
                        vec![candidate(i), candidate(j), candidate(k)],
                        &saved,
                        |(id, ready)| ready.then_some(id),
                    );
                    assert_eq!(actual, Some(expected));
                }
            }
        }
    }

    #[test]
    fn reconcile_v0012_implicit_fallback_rejects_display_airplay_and_virtual_without_banning_the_system_default() {
        let candidates = [
            ("airplay", *b"airp"), ("hdmi", *b"hdmi"), ("displayport", *b"dprt"),
            ("virtual", *b"virt"), ("aggregate", *b"grup"),
        ];
        let preferred = candidates.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>();
        let preflights = std::cell::Cell::new(0);
        let choose_alternative = |available: &[(&str, [u8; 4])], exclude_builtin| {
            let ranked = available.iter().filter_map(|&(id, transport)| {
                let priority = implicit_fallback_priority(transport, exclude_builtin)?;
                Some((priority, id.to_owned(), id.to_owned()))
            }).collect();
            first_configurable(ranked, &preferred, |id| {
                preflights.set(preflights.get() + 1);
                Some(id)
            })
        };
        assert_eq!(
            resolve(None, |_| panic!("no fixed selection"), || Err("system default unavailable"), || {
                choose_alternative(&candidates, false)
            }),
            Err("system default unavailable")
        );
        assert_eq!(preflights.get(), 0);
        for (id, transport) in candidates {
            assert_eq!(
                resolve(None, |_| panic!(), || {
                    allows_automatic_transport(transport, true).then(|| id.to_owned()).ok_or("excluded")
                }, || panic!("usable system default must not enumerate alternatives")),
                Ok(id.to_owned()),
            );
        }
        assert_eq!(choose_alternative(&[("hdmi", *b"hdmi"), ("built-in", *b"bltn"), ("usb", *b"usb ")], true), Some("usb".to_owned()));
        assert_eq!(preflights.get(), 1);
    }

    #[test]
    fn fallback_uses_real_wired_outputs_and_prefers_built_in() {
        assert!(fallback_priority(*b"bltn").unwrap() < fallback_priority(*b"usb ").unwrap());
        for transport in [
            *b"blue", *b"blea", *b"virt", *b"grup", *b"airp", *b"eavb", *b"hdmi", *b"dprt", [0; 4],
        ] {
            assert_eq!(fallback_priority(transport), None);
        }
    }
}
