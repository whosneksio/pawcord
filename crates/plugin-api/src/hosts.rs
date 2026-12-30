//! The hosts Phoenix reaches through the proxy. The payload redirects exactly these and the proxy
//! forwards to exactly these, so both sides use this one list. Voice (`*.discord.media`) and the
//! updater (`updates.discord.com`) are deliberately not on it.

pub fn is_api(host: &str) -> bool {
    ["discord.com", "ptb.discord.com", "canary.discord.com"]
        .iter()
        .any(|api| host.eq_ignore_ascii_case(api))
}

pub fn is_cdn(host: &str) -> bool {
    host.eq_ignore_ascii_case("cdn.discordapp.com")
}

/// `gateway.discord.gg`, and those a session is resumed on, such as `gateway-us-east1-b.discord.gg`.
pub fn is_gateway(host: &str) -> bool {
    const START: &[u8] = b"gateway";
    const END: &[u8] = b".discord.gg";
    let host = host.as_bytes();
    let Some(name) = host.len().checked_sub(END.len()) else {
        return false;
    };
    let (name, end) = host.split_at(name);
    end.eq_ignore_ascii_case(END)
        && name
            .get(..START.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(START))
        && !name.contains(&b'.')
}

pub fn is_routed(host: &str) -> bool {
    is_api(host) || is_cdn(host) || is_gateway(host)
}

/// Where crash reports go. Not routed: the payload keeps Phoenix from it while NoTrack is on.
pub fn is_sentry(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "sentry.io" || host.ends_with(".sentry.io")
}

#[cfg(test)]
mod tests {
    use super::{is_routed, is_sentry};

    #[test]
    fn only_the_listed_hosts() {
        for host in [
            "discord.com",
            "PTB.discord.com",
            "canary.discord.com",
            "cdn.discordapp.com",
            "gateway.discord.gg",
            "gateway-us-east1-b.discord.gg",
        ] {
            assert!(is_routed(host), "{host}");
        }
        for host in [
            "",
            "updates.discord.com",
            "latency.discord.media",
            "remote-auth-gateway.discord.gg",
            "gateway.evil.discord.gg",
            "discord.gg",
            "gateway.discord.gg.example.com",
            "evildiscord.com",
        ] {
            assert!(!is_routed(host), "{host}");
        }
    }

    #[test]
    fn the_hosts_of_sentry() {
        for host in ["sentry.io", "o6.ingest.us.Sentry.io"] {
            assert!(is_sentry(host) && !is_routed(host), "{host}");
        }
        for host in ["", "discord.com", "evilsentry.io", "sentry.io.example.com"] {
            assert!(!is_sentry(host), "{host}");
        }
    }
}
