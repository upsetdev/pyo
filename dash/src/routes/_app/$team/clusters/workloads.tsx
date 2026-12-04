import { createFileRoute } from "@tanstack/react-router";
import { InfraPage, WorkloadTable } from "~/components/pyo/infra";
import { usePyo, workloadsOf } from "~/lib/pyo/store";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/clusters/workloads")({
  head: () => ({ meta: seo({ title: "Workloads" }) }),
  component: () => {
    const s = usePyo();
    return (
      <InfraPage>
        <WorkloadTable s={s} workloads={workloadsOf(s)} />
      </InfraPage>
    );
  },
});
