import {
  CaretUpDownIcon,
  CheckIcon,
  GearIcon,
  PlusIcon,
} from "@phosphor-icons/react";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { Button } from "~/components/ui/Button";
import { Input } from "~/components/ui/Field";
import { Menu } from "~/components/ui/Menu";
import { toast } from "~/lib/pyo/toast";
import { api, currentTeam, getState, usePyo } from "~/lib/pyo/store";

export function TeamAvatar({
  name,
  size = 22,
}: {
  name: string;
  size?: number;
}) {
  return (
    <span
      aria-hidden
      style={{ width: size, height: size }}
      className="flex shrink-0 items-center justify-center rounded-full bg-primary/15 text-[10.5px] font-semibold uppercase text-primary"
    >
      {name.slice(0, 1)}
    </span>
  );
}

export function TeamSwitcher() {
  const s = usePyo();
  const ws = currentTeam(s);
  const navigate = useNavigate();
  const [creating, setCreating] = useState(false);

  // Entity pages belong to the old team; go to the new team's overview.
  const open = (slug: string) =>
    void navigate({ to: "/$team", params: { team: slug } });

  return (
    <Menu
      align="start"
      width="w-72"
      label="Switch team"
      className="w-full min-w-0"
      trigger={(p) => (
        <button
          type="button"
          {...p}
          // A form left open when the menu closed: the menu lists its
          // items again the next time.
          onClick={() => {
            setCreating(false);
            p.onClick();
          }}
          className="flex w-full min-w-0 items-center gap-2 rounded-md py-1 pl-1 pr-2 text-left transition-colors hover:bg-accent"
        >
          <TeamAvatar name={ws?.name ?? "?"} />
          <span
            title={ws?.name}
            className="min-w-0 flex-1 truncate text-[13px] font-medium text-foreground"
          >
            {ws?.name ?? "No team"}
          </span>
          <CaretUpDownIcon size={13} className="shrink-0 text-muted-foreground" />
        </button>
      )}
      items={[
        { type: "label", label: "Teams" },
        ...s.teams.map((w) => ({
          label: w.name,
          icon: <TeamAvatar name={w.name} size={18} />,
          hint: w.id === ws?.id ? <CheckIcon size={13} /> : undefined,
          current: w.id === ws?.id,
          onSelect: () => open(w.slug),
        })),
        { type: "separator" as const },
        // The form takes their place while a team is being made.
        ...(creating
          ? []
          : [
              {
                label: "Create team",
                icon: <PlusIcon size={14} />,
                keepOpen: true,
                onSelect: () => setCreating(true),
              },
              {
                label: "Team settings",
                icon: <GearIcon size={14} />,
                href: "/settings",
              },
            ]),
      ]}
      footer={(close) =>
        creating ? (
          <CreateTeamForm
            onDone={() => setCreating(false)}
            onCreated={(slug) => {
              setCreating(false);
              close();
              open(slug);
            }}
          />
        ) : null
      }
    />
  );
}

/** The switcher's own form for a new team: a name, then Create. */
function CreateTeamForm({
  onDone,
  onCreated,
}: {
  onDone: () => void;
  onCreated: (slug: string) => void;
}) {
  const s = usePyo();
  const [name, setName] = useState("");
  const [touched, setTouched] = useState(false);
  const trimmed = name.trim();
  const error = !trimmed
    ? "Name is required."
    : trimmed.length > 48
      ? "Use 48 characters or fewer."
      : s.teams.some((w) => w.name.toLowerCase() === trimmed.toLowerCase())
        ? "A team with this name exists."
        : "";

  return (
    <form
      className="space-y-2 px-1.5 pb-1.5 pt-1"
      // Tab moves between the field and the buttons here, and the arrows
      // move in the field, where in the menu they'd close it or change item.
      onKeyDown={(e) => {
        if (e.key !== "Escape") e.stopPropagation();
      }}
      onSubmit={(e) => {
        e.preventDefault();
        setTouched(true);
        if (error) return;
        const id = api.createTeam({ name: trimmed, description: "" });
        toast({
          title: `Team ${trimmed} created`,
          description: "Add a cluster to start deploying.",
        });
        const slug = getState().teams.find((t) => t.id === id)?.slug;
        if (slug) onCreated(slug);
        else onDone();
      }}
    >
      <label className="block">
        <span className="text-[11px] font-medium text-muted-foreground">
          New team
        </span>
        <Input
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value)}
          maxLength={60}
          placeholder="Platform team"
          className="mt-1"
        />
      </label>
      {touched && error ? (
        <p className="text-[12px] text-destructive">{error}</p>
      ) : null}
      <div className="flex justify-end gap-1.5">
        <Button variant="ghost" size="sm" onClick={onDone}>
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={!trimmed}>
          Create
        </Button>
      </div>
    </form>
  );
}
