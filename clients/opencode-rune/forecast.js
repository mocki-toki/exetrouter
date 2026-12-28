// History belongs to the observed account, window and exact reset cycle.
const { current: currentWindow } = require("./format");

function fresh(w, now) {
    return (
        currentWindow(w, now) &&
        Number.isFinite(w.reset_at) &&
        Number.isFinite(w.window_minutes) &&
        w.window_minutes > 0 &&
        typeof w.used_percent === "number" &&
        w.used_percent >= 0 &&
        w.used_percent <= 100
    );
}
function matches(a, b) {
    return (
        a.kind === b.kind &&
        a.window_minutes === b.window_minutes &&
        a.reset_at === b.reset_at &&
        a.observed_at === b.observed_at &&
        a.used_percent === b.used_percent
    );
}
// Monotonic observations need an intermediate value to establish a trend.
function repeatedSpend(points) {
    const first = points[0].used;
    const last = points[points.length - 1].used;
    return points.some((p) => p.used > first && p.used < last);
}

// Fit cumulative usage over several readings.
function fittedDeadline(points, w) {
    const first = points[0];
    if (w.observed_at - first.at < (w.window_minutes >= 10080 ? 600 : 120) || !repeatedSpend(points)) return null;
    let time = 0,
        usage = 0,
        squares = 0,
        products = 0;
    for (const point of points) {
        const x = point.at - first.at;
        const y = point.used - first.used;
        time += x;
        usage += y;
        squares += x * x;
        products += x * y;
    }
    const rate = (points.length * products - time * usage) / (points.length * squares - time * time);
    return rate > 0 ? w.observed_at + (100 - w.used_percent) / rate : null;
}

// A new dashboard can use closed ten-minute buckets before its first local
// observation. Keep the mutable bucket out and stop at the first discontinuity.
function recentPoints(history, w) {
    const points = [{ at: w.observed_at, used: w.used_percent }];
    if (history?.interval_seconds !== 600 || !Array.isArray(history.points)) return points;
    const liveBucket = Math.floor(w.observed_at / 600) * 600;
    let bucket = liveBucket;
    const horizon = w.window_minutes >= 10080 ? 7200 : 1800;
    for (let i = history.points.length - 1; i >= 0; i--) {
        const p = history.points[i];
        if (p.kind !== w.kind || p.hour >= liveBucket) continue;
        const next = points[points.length - 1];
        if (
            p.hour !== bucket - 600 ||
            p.reset_at !== w.reset_at ||
            p.window_minutes !== w.window_minutes ||
            !Number.isFinite(p.observed_at) ||
            p.observed_at < p.hour ||
            p.observed_at >= bucket ||
            !Number.isFinite(p.used_percent) ||
            p.used_percent < 0 ||
            p.used_percent > next.used
        ) {
            break;
        }
        points.push({ at: p.observed_at, used: p.used_percent });
        bucket = p.hour;
        if (w.observed_at - p.observed_at >= horizon) break;
    }
    return points.reverse();
}

function estimate(row, w, trend, now) {
    if (w.used_percent >= 100 || row.cooldown > now || row.preference?.enabled === false) return null;
    const idle = w.window_minutes >= 10080 ? 1800 : 300;
    const first = trend.points[0],
        last = trend.points[trend.points.length - 1];
    if (first.used === last.used && last.at - first.at >= idle) return null;
    const exhausted = row.windows.some(
        (other) =>
            currentWindow(other, now) &&
            other.window_minutes > 0 &&
            (other.remaining_percent === 0 || other.used_percent >= 100),
    );
    if (exhausted) {
        return null;
    }
    let until = Math.min(w.observed_at + 60, w.reset_at);
    if (trend.change) until = Math.min(until, trend.change + idle);
    let live = null;
    let rate = null;
    let note =
        w.window_minutes >= 10080 && row.windows.some((other) => other.window_minutes > 0 && other.window_minutes < 10080)
            ? " · without future short-window pauses"
            : "";
    for (const f of row.forecasts || []) {
        if (!matches(f, w)) {
            continue;
        }
        if (f.current_status === "quota_unchanged" || f.current_status === "reset_time_moving") return null;
        if (Number.isFinite(f.current_valid_until)) until = Math.min(until, f.current_valid_until);
        let current = f.current;
        const cal = f.calendar;
        if (cal?.current && cal.valid_until > now) {
            const short = cal.short;
            const paired = short
                ? row.windows.some((other) => matches(short, other) && fresh(other, now))
                : row.windows.length === 1;
            if (paired) {
                current = cal.current;
                until = Math.min(until, cal.valid_until);
                if (short) until = Math.min(until, short.observed_at + 60, short.reset_at);
                note = cal.pauses ? " · includes short-window pauses" : "";
            }
        }
        if (current) {
            live = current.limit_at;
            // A reset-first projection still measures consumption. The pool
            // uses the observed pace, since work can move during a short pause.
            rate = f.current?.percent_per_hour;
            if (!Number.isFinite(live) && !(Number.isFinite(rate) && rate > 0)) return null;
            // A server rate can come from one jump after a long plateau. Only
            // reject it when we can inspect the complete interval it used.
            if (f.recent_seconds > 0 && !repeatedSpend(trend.points)) {
                const start = w.observed_at - f.recent_seconds;
                const span = recentPoints(row.history, w).filter((p) => p.at >= start);
                if (span[0].at === start && !repeatedSpend(span)) return null;
            }
        }
        break;
    }
    if (until <= now) return null;
    if (live == null && !rate) {
        const history = recentPoints(row.history, w);
        live = fittedDeadline(history, w) ?? fittedDeadline(trend.points, w);
        if (live != null && history.length > 1 && !trend.change) {
            const lastIncrease = history.find((p) => p.used === w.used_percent);
            until = Math.min(until, lastIncrease.at + idle);
        }
    }
    if (until <= now || (live != null && (!Number.isFinite(live) || live <= now))) return null;
    if (!(Number.isFinite(rate) && rate > 0) && live != null) {
        rate = ((100 - w.used_percent) * 3600) / (live - w.observed_at);
    }
    if (!(Number.isFinite(rate) && rate > 0)) return null;
    w.pace_per_hour = rate;
    w.estimate_valid_until = until;
    w.estimate_note = note;
    return live != null && live < w.reset_at ? live : null;
}
module.exports = () => {
    let previous = {};
    return (accounts, now) => {
        const kept = {};
        let size = 0;
        for (const row of accounts) {
            for (const w of row.windows) {
                w.estimated_limit_at = null;
                w.pace_per_hour = null;
                if (
                    size >= 128 ||
                    row.refreshFailed ||
                    !fresh(w, now) ||
                    (w.kind !== "primary" && w.kind !== "secondary")
                ) {
                    continue;
                }
                const key = String(row.id) + (":" + (String(row.key || row.label) + (":" + w.kind)));
                const trend = previous[key] || { points: [] };
                const points = trend.points;
                let last = points[points.length - 1];
                if (last && w.observed_at < last.at) {
                    kept[key] = trend;
                    size += 1;
                    continue;
                }
                if (
                    last &&
                    (trend.reset !== w.reset_at ||
                        trend.minutes !== w.window_minutes ||
                        w.used_percent < last.used ||
                        w.observed_at - last.at > 60 ||
                        (w.observed_at === last.at && w.used_percent !== last.used))
                ) {
                    points.length = 0;
                    trend.change = null;
                    last = null;
                }
                if (!last || last.at !== w.observed_at) {
                    if (last && last.used < w.used_percent) {
                        trend.change = w.observed_at;
                    }
                    points.push({ at: w.observed_at, used: w.used_percent });
                    const cutoff = w.observed_at - (w.window_minutes >= 10080 ? 1800 : 300);
                    while (points.length > 256 || (points.length > 1 && points[1].at <= cutoff)) {
                        points.shift();
                    }
                }
                trend.minutes = w.window_minutes;
                trend.reset = w.reset_at;
                kept[key] = trend;
                size += 1;
                w.estimated_limit_at = estimate(row, w, trend, now);
            }
        }
        previous = kept;
    };
};
