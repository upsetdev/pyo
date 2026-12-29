import { createFileRoute } from "@tanstack/react-router";
import { DeploymentsTable } from "~/components/pyo/DeploymentsTable";
import { SplitCard } from "~/components/pyo/TrafficSplit";
import { deploymentsWhere, usePyo, serviceIdOf } from "~/lib/pyo/store";

export const Route = createFileRoute(
  "/_app/$team/$projectId_/$serviceId/deployments",
)({
  component: () => {
    const serviceId = serviceIdOf(Route.useParams());
    const s = usePyo();
    const app = s.services.find((a) => a.id === serviceId);
    const own = deploymentsWhere(s, { serviceId });
    const table = (deployments: typeof own) => (
      <DeploymentsTable s={s} deployments={deployments} showService={false} />
    );
    if (!app?.split) return table(own);
    // The new version's deployments are its copy's.
    const theirs = deploymentsWhere(s, { serviceId: app.split.newServiceId });
    return (
      <div className="space-y-7">
        <SplitCard app={app} split={app.split} />
        {table([...own, ...theirs].sort((a, b) => b.createdAt - a.createdAt))}
      </div>
    );
  },
});
