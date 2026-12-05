// The body colour of the car's drawing (pages/car-picture.js, on Settings: Cars): the colour an admin chose for the car
// (`config.paint_color`, `#rrggbb`), else the colour of the paint the car reports (`config.paint`, a name: the Tesla
// API's `exterior_color` as `PearlWhite`, the car's own word as `Pearl White`, or what an admin typed), else silver.
// Pure: no DOM, nothing stored. The hexes are approximate and made up here for a drawing: nothing of Tesla's artwork is
// used. `ink` is the colour that reads on the paint (the drawing's FRONT and REAR words, the glass tint).

/** The colour of a car with no choice and no paint name that is known: silver. */
export const SILVER = '#b8bcc0';

/** `#rrggbb` (any case). */
export const isHex = (v) => typeof v === 'string' && /^#[0-9a-fA-F]{6}$/.test(v);

/**
 * A paint name as the keys of PAINT write it: lower case, letters only, and without the words that only say what the
 * finish is (`Multi-Coat`, `Metallic`, `Paint`, `Tri-Coat`). So `PearlWhite`, `Pearl White` and
 * `Pearl White Multi-Coat` are all `pearlwhite`.
 */
export function normalizeName(name) {
  let s = String(name ?? '').toLowerCase().replace(/[^a-z]/g, '');
  // (repeated until none is left at the end: `Midnight Silver Metallic Paint` loses both words)
  for (let cut = true; cut;) {
    cut = false;
    for (const suffix of ['multicoat', 'tricoat', 'metallic', 'paint']) {
      if (s.length > suffix.length && s.endsWith(suffix)) { s = s.slice(0, -suffix.length); cut = true; }
    }
  }
  return s;
}

/** The paints by their normalised name. */
export const PAINT = Object.freeze({
  pearlwhite: '#eceeed',
  solidwhite: '#f3f3f1',
  white: '#f3f3f1',
  solidblack: '#17181a',
  black: '#17181a',
  obsidianblack: '#1c1b22',
  diamondblack: '#121316',
  midnightsilver: '#4b4f55',
  silver: '#b8bcc0',
  quicksilver: '#a6aaae',
  stealthgrey: '#4a4d52',
  stealthgray: '#4a4d52',
  steelgrey: '#6b6f75',
  steelgray: '#6b6f75',
  deepblue: '#1f3b73',
  marineblue: '#2b4a7a',
  red: '#a3151c',
  ultrared: '#a3151c',
  midnightcherryred: '#4a0f19',
});

/** When no name matches, a colour word in it decides (the first of these found). */
export const WORDS = Object.freeze([
  ['white', '#f3f3f1'], ['black', '#17181a'], ['silver', '#b8bcc0'], ['grey', '#6b6f75'], ['gray', '#6b6f75'],
  ['blue', '#2b4a7a'], ['red', '#a3151c'], ['green', '#2e6b4f'], ['brown', '#5a4636'],
]);

/** The colour a paint name stands for, or null when nothing in it is known. */
export function hexOfName(name) {
  const key = normalizeName(name);
  if (!key) return null;
  if (Object.hasOwn(PAINT, key)) return PAINT[key];
  const word = WORDS.find(([w]) => key.includes(w));
  return word ? word[1] : null;
}

/** The relative luminance of `#rrggbb` (WCAG): 0 black to 1 white. */
export function luminance(hex) {
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
}

/** The ink that reads on the colour: dark on a light paint, light on a dark one (the switch is where both read equally well, a relative luminance of 0.18: at least 3.9 to 1 either way). */
export const inkOn = (hex) => (luminance(hex) > 0.18 ? '#16181b' : '#f2f3f5');

/**
 * The paint of a car (`/cars/{car}`): `{ hex, ink, source: 'owner' | 'reported' | 'default', name }` (`name`: the
 * paint's name when there is one, for words beside the colour).
 */
export function paintOf(car) {
  const owner = car?.config?.paint_color?.value;
  const name = car?.config?.paint?.value;
  const named = typeof name === 'string' && name.trim() ? name.trim() : null;
  if (isHex(owner)) {
    const hex = owner.toLowerCase();
    return { hex, ink: inkOn(hex), source: 'owner', name: named };
  }
  const reported = named ? hexOfName(named) : null;
  if (reported) return { hex: reported, ink: inkOn(reported), source: 'reported', name: named };
  return { hex: SILVER, ink: inkOn(SILVER), source: 'default', name: named };
}

/** The paint in words, for the settings: "Midnight Silver (the car's own report)", "Silver (nothing reported)". */
export function paintWords(car) {
  const p = paintOf(car);
  const by = car?.config?.paint?.source;
  const from = { can: 'the car’s own report', tesla_api: 'the Tesla API', teslamate: 'TeslaMate', owner: 'typed', vin: 'the VIN' }[by] || 'reported';
  if (p.source === 'owner') return 'The colour you chose';
  if (p.source === 'reported') return `${p.name} (${from})`;
  return p.name ? `Silver (${p.name} is not a colour known here)` : 'Silver (nothing reported)';
}
