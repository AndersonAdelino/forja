// The employees as small smiths (approved: docs/design/prototype/Characters.dc.html). The pose
// is the real state; the look is derived from the employee id, never from the name.
import { useSyncExternalStore, type CSSProperties } from "react";
import { useT } from "./i18n";
import type { SmithState } from "./useForja";

const SKIN = ["#e2a57a", "#c9895c", "#9c6742", "#f0c19c"];
const HAIR = ["#7a3b22", "#2a2220", "#c9953f", "#9a928e"];
const APRON = ["#c76a2c", "#3f7288", "#5d7a46", "#8a5a83"];

type Look = { skin: string; hair: string; apron: string; style: number };

export function lookOf(id: number): Look {
  // Consecutive ids differ in every trait; the quotients vary the combinations later.
  const turn = (stride: number, shift: number) => (id * stride + Math.floor(id / 4) * shift) % 4;
  return { skin: SKIN[turn(3, 1)], hair: HAIR[turn(1, 1)], apron: APRON[turn(1, 2)], style: turn(1, 3) };
}

/** Head centred on (x, y). */
function Head({ x, y, look, face }: { x: number; y: number; look: Look; face: "open" | "happy" | "asleep" }) {
  const eyes = face === "happy" ? -1 : 1;
  return (
    <g transform={`translate(${x} ${y})`}>
      {look.style === 0 && <circle cx="17" cy="-13" r="11" fill={look.hair} />}
      <circle r="21" fill={look.skin} />
      <g fill={look.hair}>
        {look.style === 0 && <path d="M-22-1c0-30 44-31 44-2-8-1-14-5-17-11-5 7-15 12-27 13z" />}
        {look.style === 1 && <path d="M-21-4c0-27 42-27 42 0l-6-5-6 4-8-5-8 5-7-4z" />}
        {look.style === 2 && (
          <>
            <circle cx="-15" cy="-13" r="9" /><circle cx="-3" cy="-19" r="10" />
            <circle cx="10" cy="-17" r="9" /><circle cx="18" cy="-8" r="8" />
          </>
        )}
        {look.style === 3 && <path d="M-24 12v-14c0-31 48-31 48 0v14h-7v-15c-9 0-18-3-23-9-3 5-7 8-11 9v15z" />}
      </g>
      {face === "asleep" ? (
        <path d="M-12 3q4 3 8 0M2 3q4 3 8 0" stroke="#1b1512" strokeWidth="2" fill="none" strokeLinecap="round" />
      ) : (
        <g className="smith-blink">
          <circle cx={eyes < 0 ? -6 : -4} cy={eyes} r="2.6" fill="#1b1512" />
          <circle cx={eyes < 0 ? 8 : 10} cy={eyes} r="2.6" fill="#1b1512" />
        </g>
      )}
      {face === "happy" && <path d="M-4 9q6 7 12 0" stroke="#1b1512" strokeWidth="2.2" fill="none" strokeLinecap="round" />}
    </g>
  );
}

/** Torso, apron and legs, with the left edge of the shoulders at (x, 92). */
function Body({ x, look }: { x: number; look: Look }) {
  return (
    <g transform={`translate(${x - 44} 0)`}>
      <path d="M44 132v-22c0-24 48-24 48 0v22z" fill="#4a4442" />
      <path d="M54 92h28l5 40h-38z" fill={look.apron} />
      <path d="M54 92l-4-8M82 92l4-8" stroke={look.apron} strokeWidth="3" />
      <rect x="50" y="132" width="13" height="18" rx="3" fill="#2e2927" />
      <rect x="73" y="132" width="13" height="18" rx="3" fill="#2e2927" />
    </g>
  );
}

const arm = (d: string, look: Look) => <path d={d} stroke={look.skin} strokeWidth="10" strokeLinecap="round" />;

const SPARKS: [number, number, number, string][] = [
  [-22, -26, 2.6, "#ffd08a"], [24, -22, 2.2, "#ffb057"], [34, -6, 1.8, "#ffd08a"],
  [-8, -36, 2, "#fff0cf"], [14, -34, 1.6, "#ff8a3d"],
];

function Working({ look }: { look: Look }) {
  return (
    <>
      <path d="M118 120h52c0 8 7 12 18 12v5h-24c-6 0-9 3-9 8h5l5 12h-52l5-12h5c0-6-4-10-10-12-9-2-14-6-14-13z" fill="#6f6764" />
      <path d="M118 120h52v4h-63z" fill="#8d8481" />
      <path className="smith-glow" d="M128 110h26l4 9h-34z" fill="#ff8a3d" />
      <path d="M130 112h22" stroke="#ffd08a" strokeWidth="2" strokeLinecap="round" />
      <g transform="translate(0 8)">
        <g className="smith-lean">
          <Body x={44} look={look} />
          <Head x={68} y={62} look={look} face="open" />
        </g>
        <g className="smith-hammer">
          {arm("M78 96L108 86", look)}
          <path d="M104 90L130 74" stroke="#a9825d" strokeWidth="6" strokeLinecap="round" />
          <rect x="121" y="58" width="20" height="30" rx="4" transform="rotate(-32 131 73)" fill="#b9b2af" />
        </g>
      </g>
      {SPARKS.map(([x, y, r, fill]) => (
        <circle key={`${x}${y}`} className="smith-spark" style={{ "--x": `${x}px`, "--y": `${y}px` } as CSSProperties} cx="140" cy="112" r={r} fill={fill} />
      ))}
    </>
  );
}

function Testing({ look }: { look: Look }) {
  return (
    <>
      <g transform="translate(0 8)">
        <Body x={46} look={look} />
        <Head x={70} y={62} look={look} face="open" />
      </g>
      <path d="M122 118h60l-6 40h-48z" fill="#5a463a" />
      <path d="M124 130h56M127 146h50" stroke="#8d8481" strokeWidth="3" />
      <ellipse cx="152" cy="118" rx="30" ry="6" fill="#7fb4d6" />
      <g transform="translate(0 8)">
        <g className="smith-dip">
          {arm("M86 96L108 100", look)}
          <path d="M106 100L146 108M106 104L146 116" stroke="#b9b2af" strokeWidth="3" strokeLinecap="round" />
          <path className="smith-glow" d="M142 107h16l4 9h-24z" fill="#ff8a3d" />
          <path d="M144 109h12" stroke="#ffd08a" strokeWidth="2" strokeLinecap="round" />
        </g>
      </g>
      {[142, 156, 168].map((x) => (
        <path key={x} className="smith-steam" d={`M${x} 106q-7-10 0-18t0-18`} stroke="#cfe6f5" strokeWidth="3" fill="none" strokeLinecap="round" />
      ))}
    </>
  );
}

function Showing({ look }: { look: Look }) {
  return (
    <g transform="translate(0 8)">
      <g className="smith-wave">{arm("M60 96L36 66", look)}</g>
      <Body x={60} look={look} />
      <Head x={84} y={62} look={look} face="happy" />
      <g className="smith-bob">
        <rect x="118" y="46" width="56" height="40" rx="6" fill="#ff8a3d" />
        <rect x="124" y="52" width="44" height="28" rx="3" fill="none" stroke="#ffd08a" strokeWidth="2" />
        <path d="M135 66l7 7 15-15" stroke="#1b0d03" strokeWidth="4" fill="none" strokeLinecap="round" strokeLinejoin="round" />
        {arm("M106 96L128 82", look)}
      </g>
    </g>
  );
}

function Dozing({ look }: { look: Look }) {
  return (
    <>
      <rect x="56" y="140" width="52" height="8" rx="3" fill="#5a463a" />
      <path d="M62 148l-4 10M102 148l4 10" stroke="#5a463a" strokeWidth="5" strokeLinecap="round" />
      <g className="smith-breath">
        <path d="M58 142v-24c0-24 48-24 48 0v24z" fill="#4a4442" />
        <path d="M68 104h28l4 36h-36z" fill={look.apron} />
        <Head x={86} y={84} look={look} face="asleep" />
      </g>
      {arm("M66 116L86 132", look)}
      {[[112, 60, 16], [126, 46, 20], [142, 30, 24]].map(([x, y, size], index) => (
        <text key={x} className="smith-z" style={{ animationDelay: `${index * 0.8}s` }} x={x} y={y} fontWeight="600" fontSize={size} fill="#a79e99">z</text>
      ))}
    </>
  );
}

const POSES = { working: Working, testing: Testing, waiting: Showing, idle: Dozing };
// Small sizes are cropped to the figure so it stays readable.
const CROPS: Record<SmithState, string> = {
  working: "40 36 152 126", testing: "42 36 146 126", waiting: "28 40 152 122", idle: "46 8 128 154",
};

// One slow clock for every moving smith. It runs only while one is on screen.
// Every swap repaints the window. Measured on a working Home: about 14% of one core at 280 ms,
// 9% at 700 ms.
const FRAME_MS = 800;
const watchers = new Set<() => void>();
let beat = 0;
let timer: number | undefined;

function subscribe(watcher: () => void) {
  watchers.add(watcher);
  timer ??= window.setInterval(() => {
    if (document.hidden) return;
    beat += 1;
    watchers.forEach((each) => each());
  }, FRAME_MS);
  return () => {
    watchers.delete(watcher);
    if (watchers.size > 0) return;
    window.clearInterval(timer);
    timer = undefined;
  };
}
const never = () => () => {};

/** The current step of a moving smith; null for still poses and reduced motion. */
function useBeat(state: SmithState, animate: boolean) {
  const moving = animate && (state === "working" || state === "testing") && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  return useSyncExternalStore(moving ? subscribe : never, () => (moving ? beat : null));
}

type Props = {
  id: number;
  name: string;
  state: SmithState;
  size?: "small" | "medium" | "large";
  /** True where the text next to it already says the state. */
  decorative?: boolean;
};

export default function EmployeeAvatar({ id, name, state, size = "medium", decorative = false }: Props) {
  const { t } = useT();
  const Pose = POSES[state];
  // The small copies on the production line hold still: one moving smith says it, and each costs.
  const step = useBeat(state, size !== "small");
  const label = decorative ? { "aria-hidden": true } : { role: "img", "aria-label": t.avatar[state](name) };
  return (
    <svg className={`smith smith--${size}`} data-state={state} data-frame={step === null ? undefined : step % 2} data-blink={step !== null && step % 10 === 9} viewBox={size === "large" ? "0 0 220 168" : CROPS[state]} focusable="false" {...label}>
      {size === "large" && <path d="M14 158h192" stroke="#332c28" strokeWidth="2" strokeLinecap="round" />}
      <Pose look={lookOf(id)} />
    </svg>
  );
}
