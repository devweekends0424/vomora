//! Bounded, session-only evidence for exact provider/endpoint/model routes.
use std::collections::VecDeque;

const MAX_ROUTES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireEvidence {
    BufferedJson,
    NdjsonText,
}

/// Successful receipts from actual replies, not a prediction of server support.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ObservedFormats {
    pub(crate) buffered_json: bool,
    pub(crate) ndjson_text: bool,
}

impl ObservedFormats {
    fn record(&mut self, evidence: WireEvidence) {
        match evidence {
            WireEvidence::BufferedJson => self.buffered_json = true,
            WireEvidence::NdjsonText => self.ndjson_text = true,
        }
    }
}

pub(crate) struct LocalReplyEvidence<Route> {
    entries: VecDeque<(Route, ObservedFormats)>,
}

impl<Route> Default for LocalReplyEvidence<Route> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }
}

impl<Route: PartialEq> LocalReplyEvidence<Route> {
    pub(crate) fn observe(&mut self, route: Route, evidence: WireEvidence) {
        let previous = self
            .entries
            .iter()
            .position(|(existing, _)| existing == &route)
            .and_then(|index| self.entries.remove(index));
        let mut formats = previous.map(|(_, formats)| formats).unwrap_or_default();
        formats.record(evidence);
        self.entries.push_back((route, formats));
        while self.entries.len() > MAX_ROUTES {
            self.entries.pop_front();
        }
    }

    pub(crate) fn forget_streaming(&mut self) {
        for (_, formats) in &mut self.entries { formats.ndjson_text = false; }
        self.entries.retain(|(_, formats)| formats.buffered_json);
    }

    pub(crate) fn forget_matching(&mut self, mut affected: impl FnMut(&Route) -> bool) {
        self.entries.retain(|(route, _)| !affected(route));
    }

    pub(crate) fn for_route(&self, route: &Route) -> ObservedFormats {
        self.entries
            .iter()
            .find_map(|(existing, formats)| (existing == route).then_some(*formats))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUFFERED: ObservedFormats = ObservedFormats {
        buffered_json: true,
        ndjson_text: false,
    };
    const STREAMED: ObservedFormats = ObservedFormats {
        buffered_json: false,
        ndjson_text: true,
    };

    #[test]
    fn distinct_endpoint_provider_and_model_are_never_assumed() {
        let mut seen = LocalReplyEvidence::default();
        let primary = ("ollama", "11434", "primary");
        let alternate = ("compatible", "1234", "other");
        seen.observe(primary, WireEvidence::NdjsonText);
        seen.observe(alternate, WireEvidence::BufferedJson);
        assert_eq!(seen.for_route(&primary), STREAMED);
        assert_eq!(seen.for_route(&alternate), BUFFERED);
        for unknown in [
            ("compatible", "11434", "primary"),
            ("ollama", "1234", "primary"),
            ("ollama", "11434", "other"),
        ] {
            assert_eq!(seen.for_route(&unknown), ObservedFormats::default());
        }
    }

    #[test]
    fn each_format_is_independent_and_neither_erases_the_other() {
        let mut seen = LocalReplyEvidence::default();
        for (route, first, second, expected_first) in [
            (
                "buffered-first",
                WireEvidence::BufferedJson,
                WireEvidence::NdjsonText,
                BUFFERED,
            ),
            (
                "streamed-first",
                WireEvidence::NdjsonText,
                WireEvidence::BufferedJson,
                STREAMED,
            ),
        ] {
            assert_eq!(seen.for_route(&route), ObservedFormats::default());
            seen.observe(route, first);
            assert_eq!(seen.for_route(&route), expected_first);
            seen.observe(route, second);
            seen.observe(route, first);
            assert_eq!(
                seen.for_route(&route),
                ObservedFormats {
                    buffered_json: true,
                    ndjson_text: true
                },
            );
        }
        assert_eq!(seen.entries.len(), 2);
    }

    #[test]
    fn capacity_evicts_the_oldest_observation_not_a_refreshed_route() {
        let mut seen = LocalReplyEvidence::default();
        for route in 0..MAX_ROUTES {
            seen.observe(route, WireEvidence::BufferedJson);
        }
        seen.observe(0, WireEvidence::NdjsonText);
        seen.observe(MAX_ROUTES, WireEvidence::BufferedJson);
        assert_eq!(seen.entries.len(), MAX_ROUTES);
        assert_eq!(
            seen.for_route(&0),
            ObservedFormats {
                buffered_json: true,
                ndjson_text: true
            }
        );
        assert_eq!(seen.for_route(&1), ObservedFormats::default());
    }
}
