// The deploy checkout's look, shared by Steps' Configure screen and the
// deploy canvas's side panel.

/** A block of settings: the flat surface every page's groups have. */
export const BLOCK = "overflow-hidden rounded-xl border border-frame-border bg-muted";

/**
 * Several blocks as one list: one surface, a line between each, so a row of
 * closed settings reads as a list instead of a stack of cards.
 */
export const BLOCK_LIST =
  "overflow-hidden rounded-xl border border-frame-border bg-muted [&>section]:rounded-none [&>section]:border-0 [&>section]:bg-transparent [&>section+section]:border-t [&>section+section]:border-divider";
