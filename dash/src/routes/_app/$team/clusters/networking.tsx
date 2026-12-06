import { createFileRoute } from "@tanstack/react-router";
import { ClusterNetworking } from "~/components/pyo/ClusterNetworking";
import { InfraPage } from "~/components/pyo/infra";
import { EmptyState, Panel } from "~/components/ui/Panel";
import { clustersIn, usePyo } from "~/lib/pyo/store";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/clusters/networking")({
  head: () => ({ meta: seo({ title: "Networking" }) }),
  component: () => {
    const s = usePyo();
    const clusters = clustersIn(s);
    return (
      <InfraPage>
        {clusters.length ? (
          clusters.map((c) => (
            <ClusterNetworking key={c.id} cluster={c} titled />
          ))
        ) : (
          <Panel>
            <EmptyState compact title="No servers yet" />
          </Panel>
        )}
      </InfraPage>
    );
  },
});
