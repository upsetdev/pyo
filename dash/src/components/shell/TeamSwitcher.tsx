import {
  CaretUpDownIcon,
  CheckIcon,
  GearSixIcon,
  PlusIcon,
} from "@phosphor-icons/react";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { AppLink } from "~/components/ui/AppLink";
import { Button } from "~/components/ui/Button";
import { inputSmClass } from "~/components/ui/Field";
import { Menu } from "~/components/ui/Menu";
import { toast } from "~/lib/pyo/toast";
import { api, currentTeam, getState, roleIn, usePyo } from "~/lib/pyo/store";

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

const itemClass =
  "flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[13px] text-foreground outline-none transition-colors hover:bg-accent focus:bg-accent";

/** Switch teams, make one, and open the current team's settings. */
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
      label="Team"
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
          className="flex w-full min-w-0 items-center gap-2 rounded-md py-1 pl-1 pr-2 text-left transition-colors hover:bg-accent aria-expanded:bg-accent"
        >
          <TeamAvatar name={ws?.name ?? "?"} />
          <span
            title={ws?.name}
            className="min-w-0 flex-1 truncate text-[13px] font-medium text-foreground"
          >
            {ws?.name ?? "No team"}
          </span>
          <CaretUpDownIcon
            size={13}
            className="shrink-0 text-muted-foreground"
            aria-hidden
          />
        </button>
      )}
    >
      {(close) => (
        <>
          <p className="px-2.5 pb-1 pt-1.5 text-[11px] font-medium text-muted-foreground">
            Teams
          </p>
          <ul role="group" aria-label="Teams">
            {s.teams.map((w) => (
              <li key={w.id} role="none">
                <button
                  type="button"
                  role="menuitem"
                  tabIndex={-1}
                  data-current={w.id === ws?.id || undefined}
                  onClick={() => {
                    close();
                    if (w.id !== ws?.id) open(w.slug);
                  }}
                  className={`${itemClass} justify-between`}
                >
                  <span className="flex min-w-0 items-center gap-2">
                    <TeamAvatar name={w.name} size={20} />
                    <span className="truncate" title={w.name}>
                      {w.name}
                    </span>
                  </span>
                  <span className="flex shrink-0 items-center gap-2 text-[11px] capitalize text-muted-foreground">
                    {roleIn(s, w.id)}
                    {w.id === ws?.id ? (
                      <CheckIcon
                        size={14}
                        weight="bold"
                        className="text-foreground"
                        aria-label="Current team"
                      />
                    ) : (
                      <span className="w-3.5" />
                    )}
                  </span>
                </button>
              </li>
            ))}
          </ul>
          <div className="my-1 h-px bg-border" role="separator" />
          {creating ? (
            <CreateTeamForm
              onCancel={() => setCreating(false)}
              onCreated={(slug) => {
                setCreating(false);
                close();
                open(slug);
              }}
            />
          ) : (
            <>
              <button
                type="button"
                role="menuitem"
                tabIndex={-1}
                onClick={() => setCreating(true)}
                className={`${itemClass} text-muted-foreground`}
              >
                <PlusIcon size={13} aria-hidden />
                Create team
              </button>
              <AppLink
                href="/settings"
                role="menuitem"
                tabIndex={-1}
                onClick={close}
                className={`${itemClass} text-muted-foreground`}
              >
                <GearSixIcon size={13} aria-hidden />
                Team settings
              </AppLink>
            </>
          )}
        </>
      )}
    </Menu>
  );
}

/** The switcher's own form for a new team: a name, then Create. */
function CreateTeamForm({
  onCancel,
  onCreated,
}: {
  onCancel: () => void;
  onCreated: (slug: string) => void;
}) {
  const s = usePyo();
  const [name, setName] = useState("");
  const [error, setError] = useState("");
  const trimmed = name.trim();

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
        if (!trimmed) return;
        if (s.teams.some((w) => w.name.toLowerCase() === trimmed.toLowerCase()))
          return setError("A team with this name exists.");
        const id = api.createTeam({ name: trimmed, description: "" });
        const slug = getState().teams.find((t) => t.id === id)?.slug;
        if (!slug) return setError("Could not create the team.");
        toast({
          title: `Team ${trimmed} created`,
          description: "Add a cluster to start deploying.",
        });
        onCreated(slug);
      }}
    >
      <label className="block">
        <span className="text-[11px] font-medium text-muted-foreground">
          New team
        </span>
        <input
          autoFocus
          value={name}
          onChange={(e) => {
            setName(e.target.value);
            setError("");
          }}
          maxLength={48}
          placeholder="Acme Inc."
          autoComplete="off"
          className={`${inputSmClass} mt-1 text-[13px]`}
        />
      </label>
      {error ? <p className="text-[12px] text-destructive">{error}</p> : null}
      <div className="flex justify-end gap-1.5">
        <Button variant="ghost" size="sm" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={!trimmed}>
          Create
        </Button>
      </div>
    </form>
  );
}
