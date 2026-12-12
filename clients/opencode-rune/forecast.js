// A fallback for older doctor reports. History belongs to the observed account,
// window and reset cycle; an observation cannot be reused after a transfer.
function fresh(w, now) {
    return (
        w.status === "current" &&
        typeof w.observed_at === "number" &&
        w.observed_at <= now &&
        now - w.observed_at < 60 &&
        typeof w.reset_at === "number" &&
        w.reset_at > now &&
        typeof w.window_minutes === "number" &&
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
function estimate(row, w, trend, now) {
    if (w.used_percent >= 100) {
        return null;
    }
    const idle = w.window_minutes >= 10080 ? 1800 : 300;
    const first = trend.points[0],
        last = trend.points[trend.points.length - 1];
    if ((trend.change && now - trend.change >= idle) || (first.used === last.used && last.at - first.at >= idle)) {
        return null;
    }
    if (w.window_minutes >= 10080) {
        for (const other of row.windows) {
            if (fresh(other, now) && other.window_minutes < 10080 && other.used_percent >= 100) {
                return null;
            }
        }
    }
    let live = null,
        usual = null;
    for (const f of row.forecasts || []) {
        if (!matches(f, w)) {
            continue;
        }
        if (f.current_status === "quota_unchanged" || (f.current_valid_until && f.current_valid_until <= now)) {
            return null;
        }
        let current = f.current;
        const cal = f.calendar;
        if (cal && cal.current && cal.valid_until && cal.valid_until > now) {
            const short = cal.short;
            if (!short && row.windows.length === 1) {
                current = cal.current;
            }
            for (const other of row.windows) {
                if (short && matches(short, other) && fresh(other, now)) {
                    current = cal.current;
                }
            }
        }
        if (current) {
            live = current.limit_at;
            if (!live) {
                return null;
            }
        }
        usual = f.usual && f.usual.limit_at;
        break;
    }
    if (!live && trend.change && last.at === w.observed_at && last.at - first.at >= 60 && last.used > first.used) {
        live = last.at + ((100 - last.used) * (last.at - first.at)) / (last.used - first.used);
    }
    if (!live || live <= now || live >= w.reset_at) {
        return null;
    }
    return usual && usual > now && usual < w.reset_at ? (live + usual) / 2 : live;
}
module.exports = () => {
    let previous = {};
    return (accounts, now) => {
        const kept = {};
        let size = 0;
        for (const row of accounts) {
            for (const w of row.windows) {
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
