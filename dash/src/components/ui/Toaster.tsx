import {
  CheckIcon,
  CircleNotchIcon,
  ExclamationMarkIcon,
  InfoIcon,
  WarningIcon,
  XIcon,
  type Icon,
} from "@phosphor-icons/react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  dismissToast,
  holdToasts,
  useToasts,
  type Toast,
  type ToastTone,
} from "~/lib/pyo/toast";
import { AppLink } from "./AppLink";

// Toasts, bottom centre: a dark pill in both themes, one line where the text
// fits. At rest the newest sits in front and up to two older ones show as
// edges behind it; hovering or focusing the stack spreads them out into a
// column. Escape closes the focused toast; so does a flick down.

/** Shown at once; older toasts wait out of sight. */
const DEPTH = 3;
/** How far each card behind peeks out, and how much smaller it is. */
const PEEK = 7;
const SHRINK = 0.045;
/** Space between spread-out cards. */
const SPACING = 8;

/** The widest a pill gets. Longer text wraps. */
const WIDEST = "min(520px, calc(100vw - 2rem))";

// Tone mark: a glyph in the tone's colour, the pill stays neutral. The pill
// is dark in both themes, so these are the dark theme's tones.
const marks: Record<ToastTone, { icon: Icon; color: string }> = {
  success: { icon: CheckIcon, color: "text-[hsl(152_60%_48%)]" },
  error: { icon: ExclamationMarkIcon, color: "text-[hsl(0_75%_62%)]" },
  warning: { icon: WarningIcon, color: "text-[hsl(38_92%_56%)]" },
  info: { icon: InfoIcon, color: "text-[hsl(222_100%_70%)]" },
  loading: { icon: CircleNotchIcon, color: "text-white/80" },
};

type Size = { w: number; h: number };

/** A title ends its sentence before the description follows on the same line. */
function sentence(title: string) {
  return /[.!?…:]$/.test(title) ? title : `${title}.`;
}

function spoken(t: Toast | undefined) {
  return t ? [t.title, t.description].filter(Boolean).join(". ") : "";
}

export function Toaster() {
  const toasts = useToasts();
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [sizes, setSizes] = useState<Record<number, Size>>({});
  const stack = useRef<HTMLOListElement>(null);

  const shown = toasts.filter((t) => !t.leaving);
  const spread = (hovered || focused) && shown.length > 0;

  useEffect(() => holdToasts("hover", hovered), [hovered]);
  useEffect(() => holdToasts("focus", focused), [focused]);
  useEffect(() => {
    const sync = () => holdToasts("hidden", document.hidden);
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => {
      document.removeEventListener("visibilitychange", sync);
      holdToasts("hidden", false);
    };
  }, []);
  // The stack empties under the pointer (closed with a click): reset.
  useEffect(() => {
    if (!shown.length) setHovered(false);
  }, [shown.length]);

  const size = (id: number) => sizes[id]?.h ?? 0;
  const frontSize = size(shown[0]?.id);
  const frontWidth = sizes[shown[0]?.id]?.w ?? 0;
  // Bottom edge to each card's bottom when spread out.
  const lift: Record<number, number> = {};
  let acc = 0;
  for (const t of shown.slice(0, DEPTH)) {
    lift[t.id] = acc;
    acc += size(t.id) + SPACING;
  }

  const report = useCallback(
    (id: number, w: number, h: number) =>
      setSizes((s) =>
        s[id]?.w === w && s[id]?.h === h ? s : { ...s, [id]: { w, h } },
      ),
    [],
  );

  const closeAndMoveOn = (id: number) => {
    const next = shown.find((t) => t.id !== id);
    dismissToast(id);
    stack.current
      ?.querySelector<HTMLElement>(
        `[data-toast="${next?.id}"] :is(a, button)`,
      )
      ?.focus();
  };

  return (
    <section
      aria-label="Notifications"
      className="pointer-events-none fixed inset-x-0 bottom-4 z-[60] mx-auto"
      style={{ width: WIDEST }}
    >
      <ol
        ref={stack}
        className="relative"
        style={{ height: spread ? Math.max(acc - SPACING, 0) : frontSize }}
        onMouseEnter={() => setHovered(true)}
        onMouseLeave={() => setHovered(false)}
        onFocus={() => setFocused(true)}
        onBlur={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget)) setFocused(false);
        }}
      >
        {toasts.map((t) => {
          const depth = shown.indexOf(t);
          return (
            <ToastCard
              key={t.id}
              toast={t}
              depth={depth}
              spread={spread}
              lift={lift[t.id] ?? 0}
              frontSize={frontSize}
              frontWidth={frontWidth}
              onSize={report}
              onEscape={closeAndMoveOn}
            />
          );
        })}
      </ol>
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
        {shown[0]?.tone === "error" ? "" : spoken(shown[0])}
      </div>
      <div role="alert" aria-live="assertive" aria-atomic="true" className="sr-only">
        {spoken(shown.find((t) => t.tone === "error"))}
      </div>
    </section>
  );
}

function ToastCard({
  toast: t,
  depth,
  spread,
  lift,
  frontSize,
  frontWidth,
  onSize,
  onEscape,
}: {
  toast: Toast;
  /** 0 in front, -1 while leaving. */
  depth: number;
  spread: boolean;
  lift: number;
  frontSize: number;
  frontWidth: number;
  onSize: (id: number, width: number, height: number) => void;
  onEscape: (id: number) => void;
}) {
  const item = useRef<HTMLLIElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const [arriving, setArriving] = useState(true);
  const [size, setSize] = useState<Size>();
  const settled = useRef({ y: 0, scale: 1, z: 0 });
  const grab = useRef<{ y0: number; t0: number; dy: number } | null>(null);

  // Commit the arriving pose, force a style flush, then let it move.
  useLayoutEffect(() => {
    item.current?.getBoundingClientRect();
    setArriving(false);
  }, []);

  useLayoutEffect(() => {
    const el = body.current;
    if (!el) return;
    const measure = () => {
      const w = el.offsetWidth;
      const h = el.offsetHeight;
      setSize((s) => (s?.w === w && s.h === h ? s : { w, h }));
      onSize(t.id, w, h);
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [t.id, onSize]);

  const front = depth === 0;
  const buried = depth >= DEPTH;
  const behind = !front && !spread && !t.leaving;
  const level = Math.min(Math.max(depth, 0), DEPTH - 1);

  let y = spread ? -lift : -level * PEEK;
  let scale = spread ? 1 : 1 - level * SHRINK;
  // A leaving front card fades over the one taking its place; a leaving
  // card elsewhere fades under its neighbours as they close the gap.
  let z = DEPTH + 1 - level;
  if (t.leaving) ({ y, scale, z } = settled.current);
  else settled.current = { y, scale, z: front && !spread ? DEPTH + 2 : 0 };
  let opacity = buried ? 0 : 1;
  if (arriving) {
    y += 12;
    scale *= 0.96;
    opacity = 0;
  } else if (t.leaving) {
    y += 10;
    scale *= 0.97;
    opacity = 0;
  }

  const motion = t.leaving
    ? "[transition:transform_180ms_cubic-bezier(0.4,0,1,1),opacity_160ms_ease-in]"
    : "[transition:transform_320ms_cubic-bezier(0.2,0.8,0.2,1),opacity_220ms_ease-out]";

  // Drag down to throw it away; upward barely gives.
  const setDrag = (dy: number) =>
    item.current?.style.setProperty("--drag", `${dy}px`);
  const onPointerDown = (e: ReactPointerEvent<HTMLLIElement>) => {
    if (e.button !== 0 || behind || t.leaving) return;
    if ((e.target as Element).closest("a, button")) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    grab.current = { y0: e.clientY, t0: performance.now(), dy: 0 };
    item.current?.setAttribute("data-dragging", "");
  };
  const onPointerMove = (e: ReactPointerEvent) => {
    const g = grab.current;
    if (!g) return;
    const raw = e.clientY - g.y0;
    g.dy = raw >= 0 ? raw : -Math.sqrt(-raw) * 1.5;
    setDrag(g.dy);
  };
  const onPointerEnd = () => {
    const g = grab.current;
    if (!g) return;
    grab.current = null;
    item.current?.removeAttribute("data-dragging");
    const speed = g.dy / Math.max(performance.now() - g.t0, 1);
    if (g.dy > 56 || (g.dy > 8 && speed > 0.45)) dismissToast(t.id);
    else setDrag(0);
  };

  const { icon: Mark, color } = marks[t.tone];

  return (
    <li
      ref={item}
      data-toast={t.id}
      aria-hidden={t.leaving || buried || undefined}
      inert={t.leaving || buried}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.stopPropagation();
        onEscape(t.id);
      }}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerEnd}
      onPointerCancel={onPointerEnd}
      style={
        {
          "--y": `${y}px`,
          "--scale": scale,
          zIndex: z,
          opacity,
        } as CSSProperties
      }
      className={`pointer-events-none absolute inset-x-0 bottom-0 flex origin-bottom touch-pan-x select-none justify-center [transform:translate3d(0,calc(var(--y)+var(--drag,0px)),0)_scale(var(--scale))] data-[dragging]:transition-none! motion-reduce:transform-none! motion-reduce:[transition:opacity_120ms_linear]! ${motion}`}
    >
      {/* Only the pill takes the pointer: the page beside it stays clickable.
          The strip above it joins the pills when they're spread out. */}
      <div
        className={`relative after:absolute after:inset-x-0 after:bottom-full after:h-2 ${
          t.leaving || buried ? "pointer-events-none" : "pointer-events-auto"
        }`}
      >
        <div
          className="overflow-hidden rounded-[18px] bg-[#171717] text-white shadow-[0_6px_24px_rgb(0_0_0/0.25)] ring-1 ring-white/10 transition-[height,width] duration-300 ease-[cubic-bezier(0.2,0.8,0.2,1)]"
          // Pills behind are cut to the front pill's size: only an edge shows.
          style={
            size
              ? {
                  width: behind && frontWidth ? frontWidth : size.w,
                  height: behind && frontSize ? frontSize : size.h,
                }
              : undefined
          }
        >
          <div
            ref={body}
            style={{ maxWidth: WIDEST }}
            className={`flex min-h-9 w-max items-center gap-2 py-[5px] pl-3.5 pr-[5px] transition-opacity duration-200 ${
              behind ? "opacity-0" : ""
            }`}
          >
            <Mark
              aria-hidden="true"
              size={14}
              weight="bold"
              className={`shrink-0 ${color} ${
                t.tone === "loading"
                  ? "animate-spin motion-reduce:animate-none"
                  : ""
              }`}
            />
            <p
              title={t.description}
              className="line-clamp-3 min-w-0 break-words py-0.5 text-[12.5px] font-medium leading-[18px] text-white"
            >
              {t.description ? (
                <>
                  {sentence(t.title)}{" "}
                  <span className="font-normal text-white/70">
                    {t.description}
                  </span>
                </>
              ) : (
                t.title
              )}
            </p>
            {t.action ? <ToastAction toast={t} /> : null}
            <button
              type="button"
              aria-label="Dismiss"
              onClick={() => dismissToast(t.id)}
              className={`flex size-[26px] shrink-0 items-center justify-center rounded-full text-white/55 transition-[background-color,color] duration-150 hover:bg-white/10 hover:text-white ${FOCUS} ${
                t.action ? "" : "-ml-1"
              }`}
            >
              <XIcon size={12} weight="bold" />
            </button>
          </div>
        </div>
      </div>
    </li>
  );
}

const FOCUS =
  "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/80";

function ToastAction({ toast: t }: { toast: Toast }) {
  const { label, href, onClick } = t.action!;
  const go = () => {
    onClick?.();
    dismissToast(t.id);
  };
  // The demo note's button: white on the dark pill.
  const look = `ml-1 inline-flex h-[26px] shrink-0 items-center whitespace-nowrap rounded-full bg-white px-[11px] text-[12.5px] font-semibold text-[#111] transition-colors duration-150 hover:bg-white/85 active:bg-white/75 ${FOCUS} focus-visible:ring-offset-2 focus-visible:ring-offset-[#171717]`;
  return href ? (
    <AppLink href={href} className={look} onClick={go}>
      {label}
    </AppLink>
  ) : (
    <button type="button" className={look} onClick={go}>
      {label}
    </button>
  );
}
