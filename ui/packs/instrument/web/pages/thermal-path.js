// The pipes of the Thermal drawings as geometry: straight lines with round corners, measured by arithmetic. (The
// browser can measure an SVG path too, but only one that is laid out, and asking it for thousands of points is slow.)
// Pure: ui/tools/thermal-math.test.js.

/**
 * A line through points, each [x, y, corner radius]. Gives { d, length, nearest(x, y) }: `d` the SVG path (also what
 * String() gives), `nearest` how far along it (whole units) the point closest to x, y is.
 */
export function path(pts) {
  let d = `M${pts[0][0]} ${pts[0][1]}`, at = [pts[0][0], pts[0][1]], length = 0;
  const pieces = []; // { from, len, point(s) }
  const line = (x, y) => {
    const [a, b] = at, len = Math.hypot(x - a, y - b);
    d += `L${x} ${y}`;
    if (len) pieces.push({ from: length, len, point: (s) => [a + ((x - a) * s) / len, b + ((y - b) * s) / len] });
    length += len; at = [x, y];
  };
  for (let i = 1; i < pts.length; i++) {
    const [x, y, r = 0] = pts[i], q = pts[i + 1];
    if (!r || !q) { line(x, y); continue; }
    const [a, b] = pts[i - 1], l1 = Math.hypot(a - x, b - y), l2 = Math.hypot(q[0] - x, q[1] - y);
    const cos = ((a - x) * (q[0] - x) + (b - y) * (q[1] - y)) / (l1 * l2), half = Math.acos(Math.max(-1, Math.min(1, cos))) / 2;
    // (a corner takes at most half of each side it joins)
    const t = Math.min(r / Math.tan(half), l1 * 0.5, l2 * 0.5), rr = t * Math.tan(half);
    const turn = (x - a) * (q[1] - y) - (y - b) * (q[0] - x) > 0 ? 1 : -1;
    const u = [(x - a) / l1, (y - b) / l1]; // the way it comes in
    line(x - u[0] * t, y - u[1] * t);
    const c = [at[0] - u[1] * rr * turn, at[1] + u[0] * rr * turn], a0 = Math.atan2(at[1] - c[1], at[0] - c[0]);
    const end = [x + ((q[0] - x) / l2) * t, y + ((q[1] - y) / l2) * t], len = rr * (Math.PI - 2 * half);
    d += `A${rr} ${rr} 0 0 ${turn > 0 ? 1 : 0} ${end[0]} ${end[1]}`;
    if (len) pieces.push({ from: length, len, point: (s) => [c[0] + rr * Math.cos(a0 + (turn * s) / rr), c[1] + rr * Math.sin(a0 + (turn * s) / rr)] });
    length += len; at = end;
  }
  const nearest = (x, y) => {
    let best = 0, far = Infinity;
    for (const p of pieces) {
      for (let s = Math.ceil(p.from); s <= p.from + p.len; s++) {
        const [a, b] = p.point(s - p.from), q = (a - x) ** 2 + (b - y) ** 2;
        if (q < far) { far = q; best = s; }
      }
    }
    return best;
  };
  return { d, length, nearest, toString: () => d };
}
