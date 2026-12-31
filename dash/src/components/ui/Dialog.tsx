import { WarningIcon, XIcon } from "@phosphor-icons/react";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  type FormEvent,
  type ReactNode,
  type RefObject,
} from "react";
import { Button } from "./Button";

// Modal dialog and side sheet on the native <dialog> element: the browser
// provides the top layer, focus containment, Escape to close and inert
// background. Focus handling is below.
//
// Flat, like a page and a menu: one surface in the page's color with a
// hairline edge. The title, then the content straight on it (fields, text,
// or groups as in Grouped.tsx), then the buttons under a divider.

/** The popup's surface: the page's color, a hairline edge, the menus' shadow. */
export const POPUP = "border border-card-border bg-canvas text-foreground shadow-pop outline-none";
const HEADER = "flex items-start justify-between gap-4 px-5 pb-3 pt-4";
/** Room on every side for a field's focus ring, which the scroll area would cut. */
const BODY = "min-h-0 flex-1 overflow-y-auto px-5 pb-5 pt-1";
const FOOTER = "flex flex-wrap items-center justify-end gap-2 border-t border-divider px-5 py-3";
const CLOSE =
  "-mr-1.5 -mt-0.5 rounded-md p-1 text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground";

// On open, focus goes to the dialog itself, not into it: screen readers
// announce it, Escape and the focus trap work, and the first Tab reaches
// its first control. Fields don't take focus on their own (no autoFocus in
// dialogs). On close, focus returns to the element that opened it.
function useNativeDialog(open: boolean, onClose: () => void) {
  const ref = useRef<HTMLDialogElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const restore = () => {
    const o = opener.current;
    opener.current = null;
    if (o?.isConnected) o.focus({ preventScroll: true });
  };
  useLayoutEffect(() => {
    const d = ref.current;
    if (!d) return;
    if (open && !d.open) {
      opener.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      d.showModal();
      d.focus({ preventScroll: true });
    }
    if (!open && d.open) {
      d.close();
      restore();
    }
  }, [open]);
  // Unmounted while open (a parent that remounts it with a new key).
  useLayoutEffect(() => {
    const d = ref.current;
    return () => {
      if (!d?.open) return;
      d.close();
      restore();
    };
  }, []);
  useEffect(() => {
    const d = ref.current;
    if (!d) return;
    const onCancel = (e: Event) => {
      e.preventDefault();
      onClose();
    };
    d.addEventListener("cancel", onCancel);
    return () => d.removeEventListener("cancel", onCancel);
  }, [onClose]);
  return ref;
}

/** Space between an anchored dialog and its button, and around it on a small screen. */
const GAP = 6;
const EDGE = 16;
/** With less room than this under its button, it moves up over it. */
const LEAST = 320;

/** Keeps the dialog under `anchor`, their right edges in line, and on the screen. */
function useAnchor(ref: RefObject<HTMLDialogElement | null>, open: boolean, anchor?: RefObject<HTMLElement | null>) {
  useLayoutEffect(() => {
    const d = ref.current;
    if (!d || !open || !anchor) return;
    const place = () => {
      const r = anchor.current?.getBoundingClientRect();
      if (!r) return;
      const top = r.bottom + GAP;
      // Taller than the room under the button: it scrolls inside.
      d.style.setProperty("--room", `${Math.max(LEAST, window.innerHeight - EDGE - top)}px`);
      const fit = (at: number, size: number, room: number) => Math.max(EDGE, Math.min(at, room - EDGE - size));
      d.style.left = `${fit(r.right - d.offsetWidth, d.offsetWidth, document.documentElement.clientWidth)}px`;
      d.style.top = `${fit(top, d.offsetHeight, window.innerHeight)}px`;
    };
    place();
    // Its height changes with what's in it.
    const ro = new ResizeObserver(place);
    ro.observe(d);
    window.addEventListener("scroll", place, true);
    window.addEventListener("resize", place);
    return () => {
      ro.disconnect();
      window.removeEventListener("scroll", place, true);
      window.removeEventListener("resize", place);
    };
  }, [ref, open, anchor]);
}

export function Dialog({
  open,
  onClose,
  title,
  description,
  children,
  footer,
  onSubmit,
  width = "max-w-lg",
  fullOnPhone = false,
  bare = false,
  anchor,
}: {
  open: boolean;
  onClose: () => void;
  title: ReactNode;
  description?: ReactNode;
  children?: ReactNode;
  footer?: ReactNode;
  /** Renders the body as a form; Enter submits. */
  onSubmit?: (e: FormEvent) => void;
  width?: string;
  /** A full-screen sheet on phones. */
  fullOnPhone?: boolean;
  /** Content made of groups (Grouped.tsx): the page's gap between them. */
  bare?: boolean;
  /** Opens under this button, with the page undimmed, instead of centered. */
  anchor?: RefObject<HTMLElement | null>;
}) {
  const ref = useNativeDialog(open, onClose);
  useAnchor(ref, open, anchor);
  const Body = onSubmit ? "form" : "div";
  const phone = fullOnPhone ? "max-sm:m-0 max-sm:h-dvh max-sm:max-h-dvh max-sm:w-full max-sm:max-w-none max-sm:rounded-none max-sm:border-0" : "";
  return (
    <dialog
      ref={ref}
      tabIndex={-1}
      aria-labelledby="dialog-title"
      onClick={(e) => e.target === e.currentTarget && onClose()}
      className={`${anchor ? "m-0 [--backdrop:transparent]" : "m-auto"} w-[calc(100%-2rem)] ${width} overflow-visible rounded-2xl p-0 ${POPUP} ${phone}`}
    >
      {open ? (
        <Body
          onSubmit={
            onSubmit
              ? (e: FormEvent) => {
                  e.preventDefault();
                  onSubmit(e);
                }
              : undefined
          }
          noValidate
          className={`flex max-h-[min(85dvh,var(--room,85dvh))] flex-col ${fullOnPhone ? "max-sm:h-full max-sm:max-h-none" : ""}`}
        >
          <div className={HEADER}>
            <div className="min-w-0">
              <h2
                id="dialog-title"
                className="text-[15px] font-semibold tracking-tight"
              >
                {title}
              </h2>
              {description ? (
                <p className="mt-1 text-[12.5px] leading-5 text-muted-foreground">
                  {description}
                </p>
              ) : null}
            </div>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              className={CLOSE}
            >
              <XIcon size={15} />
            </button>
          </div>
          {children ? <div className={`${BODY} ${bare ? "space-y-5" : ""}`}>{children}</div> : null}
          {footer ? <div className={FOOTER}>{footer}</div> : null}
        </Body>
      ) : null}
    </dialog>
  );
}

export function Sheet({
  open,
  onClose,
  title,
  description,
  children,
  footer,
  bare,
}: {
  open: boolean;
  onClose: () => void;
  title: ReactNode;
  description?: ReactNode;
  children: ReactNode;
  footer?: ReactNode;
  /** Content made of groups (Grouped.tsx): the page's gap between them. */
  bare?: boolean;
}) {
  const ref = useNativeDialog(open, onClose);
  return (
    <dialog
      ref={ref}
      tabIndex={-1}
      aria-labelledby="sheet-title"
      onClick={(e) => e.target === e.currentTarget && onClose()}
      className="sheet fixed inset-y-0 left-auto right-0 m-0 h-dvh max-h-dvh w-full max-w-md border-l border-card-border bg-canvas p-0 text-foreground shadow-pop outline-none"
    >
      {open ? (
        <div className="flex h-full flex-col">
          <div className={HEADER}>
            <div className="min-w-0">
              <h2
                id="sheet-title"
                className="text-[15px] font-semibold tracking-tight"
              >
                {title}
              </h2>
              {description ? (
                <p className="mt-1 text-[12.5px] text-muted-foreground">
                  {description}
                </p>
              ) : null}
            </div>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              className={CLOSE}
            >
              <XIcon size={15} />
            </button>
          </div>
          <div className={`${BODY} ${bare ? "space-y-5" : ""}`}>{children}</div>
          {footer ? <div className={FOOTER}>{footer}</div> : null}
        </div>
      ) : null}
    </dialog>
  );
}

/**
 * Confirmation for destructive or disruptive actions. The description names
 * what the action deletes or changes.
 */
export function ConfirmDialog({
  open,
  onClose,
  onConfirm,
  title,
  description,
  confirmLabel,
  tone = "danger",
  children,
}: {
  open: boolean;
  onClose: () => void;
  onConfirm: () => void;
  title: string;
  description: ReactNode;
  confirmLabel: string;
  tone?: "danger" | "primary";
  children?: ReactNode;
}) {
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={
        <span className="flex items-center gap-2">
          {tone === "danger" ? (
            <WarningIcon size={16} weight="fill" className="text-destructive" />
          ) : null}
          {title}
        </span>
      }
      onSubmit={() => {
        onConfirm();
        onClose();
      }}
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant={tone} size="sm">
            {confirmLabel}
          </Button>
        </>
      }
    >
      <div className="space-y-3 text-[13px] leading-5 text-muted-foreground">
        <div>{description}</div>
        {children}
      </div>
    </Dialog>
  );
}
