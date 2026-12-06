/**
 * The sidebar button's icon, the same as the docs': a rounded square with
 * its left panel filled. Drawn here so the dashboard needs no second icon
 * set.
 */
export function SidebarIcon({ size = 18 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect width="18" height="18" x="3" y="3" rx="2" />
      <path d="M5 3h4v18H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z" fill="currentColor" stroke="none" />
      <path d="M9 3v18" />
    </svg>
  );
}
