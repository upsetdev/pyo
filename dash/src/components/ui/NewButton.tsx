import { CaretDownIcon, PlusIcon } from "@phosphor-icons/react";
import { Button } from "./Button";
import { Menu, type MenuItem } from "./Menu";

/**
 * A "New" button whose menu opens on hover, and on click, tap or Enter. The
 * top bar's and the pages' New buttons are this one. The top bar's is primary
 * with a plus, and small screens show only the plus. A page header's is the
 * outline button with a caret after the label (`variant="secondary"` and
 * `caret`), and its label always shows.
 */
export function NewButton({
  items,
  width = "w-56",
  variant = "primary",
  caret = false,
}: {
  items: MenuItem[];
  width?: string;
  variant?: "primary" | "secondary";
  /** A caret after the label instead of the plus before it. */
  caret?: boolean;
}) {
  return (
    <Menu
      width={width}
      label="New"
      hover
      trigger={(p) => (
        <Button size="sm" variant={variant} {...p}>
          {caret ? (
            <>
              New
              <CaretDownIcon size={12} weight="bold" />
            </>
          ) : (
            <>
              <PlusIcon size={13} weight="bold" />
              <span className="hidden sm:inline">New</span>
            </>
          )}
        </Button>
      )}
      items={items}
    />
  );
}
