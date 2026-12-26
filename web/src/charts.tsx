import { useState } from "react";
import { clock, number, shift } from "./format";
import type { Overview, Report } from "./types";

/** How far each part of a subtitle moved, over the length of the film. The line in the middle is where it was. */
export function ShiftTrack({ moves, length }: { moves: Report["moves"]; length?: number }) {
  const [hover, setHover] = useState<number | null>(null);
  if (!moves.length) return null;
  const placed = moves.every((m) => m[0] !== null);
  if (!placed) {
    return <p className="shifts">{moves.slice(0, 12).map(([, by], i) => <span key={i} className="mono">{shift(by)}</span>)}</p>;
  }
  const points = moves as [number, number][];
  const end = length ?? points[points.length - 1][0] * 1.15 + 60;
  const most = Math.max(...points.map(([, by]) => Math.abs(by)), 0.1);
  const W = 600, H = 84, MID = H / 2;
  const x = (at: number) => (at / end) * W;
  const y = (by: number) => MID - (by / most) * (MID - 8);
  const parts = points.map(([at, by], i) => ({ from: i ? at : 0, to: points[i + 1]?.[0] ?? end, by }));
  const active = hover === null ? null : parts[hover];
  const step = end > 5400 ? 1800 : end > 1800 ? 900 : 300;
  const ticks = Array.from({ length: Math.floor(end / step) + 1 }, (_, i) => i * step).filter((t) => t < end * 0.95);
  return (
    <figure className="track">
      <div className="track-plot">
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img"
          aria-label={parts.length > 8 ? `Moved by up to ${shift(most)}` : parts.map((p) => `From ${clock(p.from)}: ${shift(p.by)}`).join(". ")}>
          {parts.map((p, i) => (
            <rect key={i} className="track-area" x={x(p.from)} width={Math.max(1, x(p.to) - x(p.from))} y={Math.min(MID, y(p.by))} height={Math.abs(y(p.by) - MID)} />
          ))}
          <line className="track-zero" x1="0" x2={W} y1={MID} y2={MID} />
          <path className="track-line" d={parts.map((p, i) => `${i ? "V" : "M0 "}${y(p.by)}H${x(p.to)}`).join("")} />
          {parts.map((p, i) => (
            <rect key={i} className="track-hit" x={x(p.from)} width={Math.max(2, x(p.to) - x(p.from))} y="0" height={H}
              onPointerEnter={() => setHover(i)} onPointerLeave={() => setHover(null)} />
          ))}
        </svg>
        {parts.length <= 6 && parts.map((p, i) => (x(p.to) - x(p.from)) / W > 0.14 && (
          <span key={i} className={`track-label ${p.by < 0 ? "track-label-low" : ""}`} style={{ left: `${(x(p.from) / W) * 100}%`, width: `${((x(p.to) - x(p.from)) / W) * 100}%` }}>{shift(p.by)}</span>
        ))}
      </div>
      <div className="track-axis" aria-hidden="true">
        {ticks.map((t) => <span key={t} style={{ left: `${(t / end) * 100}%` }}>{clock(t).slice(0, -3)}</span>)}
      </div>
      <figcaption>{active ? `${clock(active.from)} to ${clock(active.to)}: ${shift(active.by)}` : points.length > 6 ? `Up to ${shift(most).slice(1)}, changing along the way` : "Above the line: moved later. Below: earlier."}</figcaption>
    </figure>
  );
}

const SERIES = [["synced", "Synced"], ["in_sync", "Already in sync"], ["still_off", "Still off or failed"]] as const;

/** Subtitles handled per day, stacked by result. */
export function Days({ days, today }: Pick<Overview, "days" | "today">) {
  const [hover, setHover] = useState<number | null>(null);
  const totals = days.map((d) => d[0] + d[1] + d[2]);
  const most = Math.max(...totals, 1);
  const top = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 1e4, 2e4, 5e4, 1e5].find((n) => n >= most) ?? most;
  const date = (i: number) => new Date((today - days.length + 1 + i) * 864e5).toLocaleDateString(undefined, { timeZone: "UTC", day: "numeric", month: "short" });
  return (
    <figure className="days">
      <ul className="legend">
        {SERIES.map(([key, label]) => <li key={key}><i className={`swatch fill-${key}`} />{label}</li>)}
      </ul>
      <div className="days-plot">
        <div className="days-grid" aria-hidden="true"><span>{number(top)}</span><span>{top > 1 ? number(top / 2) : ""}</span><span>0</span></div>
        {days.map((d, i) => (
          <div key={i} className="day" tabIndex={totals[i] ? 0 : -1} aria-label={`${date(i)}: ${SERIES.map(([, l], s) => `${d[s]} ${l.toLowerCase()}`).join(", ")}`}
            onPointerEnter={() => setHover(i)} onPointerLeave={() => setHover(null)} onFocus={() => setHover(i)} onBlur={() => setHover(null)}>
            <div className="day-stack" style={{ height: `${(totals[i] / top) * 100}%` }}>
              {SERIES.map(([key], s) => d[s] > 0 && <span key={key} className={`fill-${key}`} style={{ flexGrow: d[s] }} />).reverse()}
            </div>
            {hover === i && (
              <div className={`tip ${i > days.length / 2 ? "tip-left" : ""}`}>
                <b>{date(i)}</b>
                {SERIES.map(([key, label], s) => <span key={key}><i className={`swatch fill-${key}`} />{label} <b>{number(d[s])}</b></span>)}
              </div>
            )}
          </div>
        ))}
      </div>
      <div className="days-axis" aria-hidden="true"><span>{date(0)}</span><span>{date(Math.floor(days.length / 2))}</span><span>Today</span></div>
    </figure>
  );
}

const BUCKETS = ["under ¼ s", "¼ to ½ s", "½ to 1 s", "1 to 2 s", "2 to 5 s", "5 to 10 s", "over 10 s"];

/** How far off the synced subtitles were before. */
export function WasOff({ was }: { was: Overview["was"] }) {
  const counts = BUCKETS.map((_, i) => was.find(([b]) => b === i)?.[1] ?? 0);
  const most = Math.max(...counts, 1);
  return (
    <table className="bars">
      <tbody>
        {BUCKETS.map((label, i) => (
          <tr key={label}>
            <th scope="row">{label}</th>
            <td><span className="bar" style={{ width: `${(counts[i] / most) * 100}%` }} /><span className="bar-value">{number(counts[i])}</span></td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
