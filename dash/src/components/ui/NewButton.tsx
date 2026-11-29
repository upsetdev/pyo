import { PlusIcon } from "@phosphor-icons/react";
import { Button } from "./Button";
import { Menu, type MenuItem } from "./Menu";

/**
 * A "New" button whose menu opens on hover, and on click, tap or Enter. The
 * top bar's and the pages' New buttons are this one, with a plus before the
 * label. The top bar's is primary, and small screens show only the plus. A
 * page header's is the outline button (`variant="secondary"`), and its label
 * always shows. `label` is the button's text and the menu's name, "New" unless
 * a page names what it makes.
 */
export function NewButton({
  items,
  label = "New",
  width = "w-56",
  variant = "primary",
}: {
  items: MenuItem[];
  label?: string;
  width?: string;
  variant?: "primary" | "secondary";
}) {
  return (
    <Menu
      width={width}
      label={label}
      hover
      trigger={(p) => (
        <Button size="sm" variant={variant} {...p}>
          <PlusIcon size={13} weight="bold" />
          <span className={variant === "primary" ? "hidden sm:inline" : undefined}>
            {label}
          </span>
        </Button>
      )}
      items={items}
    />
  );
}
