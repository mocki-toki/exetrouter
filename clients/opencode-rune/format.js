function value(v) {
    return typeof v === "string" || typeof v === "number" ? String(v) : "Unknown";
}
function requestAge(at, now) {
    if (!Number.isFinite(at) || at > now) {
        return "Unknown";
    }
    const age = now - at;
    if (age < 60) {
        return Math.floor(age) + "s ago";
    } else if (age < 3600) {
        return Math.floor(age / 60) + "m ago";
    } else if (age < 86400) {
        return Math.floor(age / 3600) + "h ago";
    }
    return Math.floor(age / 86400) + "d ago";
}
const scales = [
    { scale: 1000000000000, suffix: "T" },
    { scale: 1000000000, suffix: "B" },
    { scale: 1000000, suffix: "M" },
    { scale: 1000, suffix: "k" },
];
// Rune 1.19 rounds compact numbers to integers even with maxFraction: 1.
// Keep distinct tick labels on small scales and round half-up as Electron does.
function compact(amount) {
    if (!Number.isFinite(amount)) return "Unknown";
    for (const { scale, suffix } of scales) {
        if (amount >= scale - scale / 20000) {
            return `${Math.round((amount * 10) / scale) / 10}${suffix.toUpperCase()}`;
        }
    }
    return String(Math.round(amount * 10) / 10);
}
function dollars(amount) {
    if (!Number.isFinite(amount)) {
        return "—";
    }
    if (amount < 0) {
        return "-" + dollars(-amount);
    }
    for (const entry of scales) {
        const scale = entry.scale;
        if (amount >= scale - scale / 20000) {
            const rounded = (amount / scale).toFixed(1).replace(/\.0$/, "");
            return "$" + (rounded + entry.suffix);
        }
    }
    if (amount > 0 && amount < 1e-8) {
        return "<$0.00000001";
    }
    if (amount % 1 === 0) {
        return "$" + amount.toFixed(0);
    }
    const places = amount < 0.0001 ? 8 : amount < 0.01 ? 5 : 2;
    const formatted = amount.toFixed(places);
    const trimmed = formatted.replace(/(\.\d\d.*?)0+$/, "$1");
    return "$" + trimmed;
}
function platformFunds(balance) {
    const initial = balance && balance.initial_usd_nanos;
    const estimate = balance && balance.exetrouter;
    let remaining = estimate && estimate.remaining_usd_nanos;
    if (
        remaining == null &&
        estimate &&
        estimate.status === "unpriced_requests" &&
        (estimate.unpriced_requests ?? 0) > 0 &&
        typeof estimate.spent_usd_nanos === "number" &&
        typeof initial === "number"
    ) {
        remaining = initial - estimate.spent_usd_nanos;
    }
    return [remaining, initial];
}
function platformFundsText(remaining, initial) {
    return (
        dollars(remaining == null ? null : remaining / 1e9) + (initial == null ? "" : ` / ${dollars(initial / 1e9)}`)
    );
}
function platformPercent(remaining, initial) {
    return remaining != null && initial > 0 ? Math.max(0, Math.min(100, (100 * remaining) / initial)) : null;
}

function fresh(at, now) {
    return Number.isFinite(at) && at <= now && now - at < 60;
}
function current(window, now) {
    return (
        window.status === "current" &&
        fresh(window.observed_at, now) &&
        (window.reset_at == null || window.reset_at > now)
    );
}
function percent(amount, digits = 1) {
    if (!Number.isFinite(amount)) return "Unknown";
    return `${amount.toFixed(digits).replace(/\.0$/, "")}%`;
}
function duration(minutes) {
    if (minutes === 10080) return "Weekly";
    if (minutes % 60 === 0) return `${minutes / 60}-hour`;
    return `${minutes}-minute`;
}
function plan(price) {
    if (!Number.isFinite(price) || price <= 0) return null;
    if (price === 20) return "Plus $20";
    if (price === 100 || price === 200) return `Pro ${dollars(price)}`;
    return `${dollars(price)}/month`;
}
function lastUsed(at, env) {
    if (!Number.isFinite(at)) return "Never";
    const minutes = Math.floor((env.now - at) / 60);
    if (minutes < 0 || minutes >= 1440) return env.date(at, "monthDay");
    if (minutes === 0) return "now";
    if (minutes < 60) return `${minutes}m ago`;
    return `${Math.floor(minutes / 60)}h ago`;
}
function platform(account) {
    const [remaining, initial] = platformFunds(account.balance);
    return {
        label: "Platform API",
        amount: platformPercent(remaining, initial),
        description: platformFundsText(remaining, initial),
    };
}

module.exports = {
    value,
    fresh,
    current,
    percent,
    duration,
    plan,
    lastUsed,
    requestAge,
    compact,
    dollars,
    platform,
};
