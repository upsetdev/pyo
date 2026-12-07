import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { InfraPage } from "~/components/pyo/infra";
import { VolumeTable } from "~/components/pyo/tables";
import { PlugsConnectedIcon, TreeStructureIcon } from "@phosphor-icons/react";
import { FilterBar } from "~/components/ui/FilterBar";
import { FilterChip } from "~/components/ui/FilterChip";
import { EmptyState, Panel } from "~/components/ui/Panel";
import { clustersIn, usePyo, volumesIn } from "~/lib/pyo/store";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/clusters/storage")({
  head: () => ({ meta: seo({ title: "Volumes" }) }),
  component: StoragePage,
});

type Attached = "all" | "attached" | "detached";

function StoragePage() {
  const s = usePyo();
  const [q, setQ] = useState("");
  const [cluster, setCluster] = useState("");
  const [attached, setAttached] = useState<Attached>("all");
  const all = volumesIn(s);
  const clusters = clustersIn(s).filter((c) =>
    all.some((v) => v.clusterId === c.id),
  );
  const needle = q.trim().toLowerCase();
  const volumes = all.filter(
    (v) =>
      (!cluster || v.clusterId === cluster) &&
      (attached === "all" || !!v.serviceId === (attached === "attached")) &&
      (!needle ||
        v.name.toLowerCase().includes(needle) ||
        (s.services.find((a) => a.id === v.serviceId)?.name ?? "").toLowerCase().includes(needle) ||
        (s.projects.find((p) => p.id === v.projectId)?.name ?? "").toLowerCase().includes(needle)),
  );
  return (
    <InfraPage>
      <div className="space-y-2">
        {all.length ? (
          <FilterBar
            search={{ value: q, onChange: setQ, label: "Search volumes by name, service or project", shortcut: "/" }}
            filtering={!!needle || !!cluster || attached !== "all"}
            onClear={() => {
              setQ("");
              setCluster("");
              setAttached("all");
            }}
          >
            {clusters.length > 1 ? (
              <FilterChip
                icon={TreeStructureIcon}
                name="Cluster"
                items={[{ value: "", label: "All clusters" }, ...clusters.map((c) => ({ value: c.id, label: c.name }))]}
                value={cluster}
                onChange={setCluster}
              />
            ) : null}
            <FilterChip
              icon={PlugsConnectedIcon}
              name="Attached"
              items={[
                { value: "all", label: "All volumes" },
                { value: "attached", label: "To a service" },
                { value: "detached", label: "Not attached" },
              ]}
              value={attached}
              onChange={(v) => setAttached(v as Attached)}
            />
          </FilterBar>
        ) : null}
        <Panel>
          {all.length && !volumes.length ? (
            <EmptyState compact title="No volumes match" />
          ) : (
            <VolumeTable s={s} volumes={volumes} showProject />
          )}
        </Panel>
      </div>
    </InfraPage>
  );
}
