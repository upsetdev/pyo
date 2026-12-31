import { createFileRoute, redirect } from "@tanstack/react-router";
import { serviceAnalytics } from "~/lib/pyo/gatewayPorts";
import { getState, serviceIdOf } from "~/lib/pyo/store";

// Analytics lives on one page; a service's "View analytics" lands there filtered
// to it (serviceAnalytics).
export const Route = createFileRoute(
  "/_app/$team/$projectId_/$serviceId/analytics",
)({
  beforeLoad: ({ params }) => {
    const app = getState().services.find((a) => a.id === serviceIdOf(params));
    throw redirect({
      to: "/$team/observability/analytics",
      params: { team: params.team },
      search: serviceAnalytics(app),
      replace: true,
    });
  },
});
