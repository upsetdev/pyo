import { createFileRoute } from "@tanstack/react-router";
import { z } from "zod";
import { AuthForm } from "~/components/auth/AuthForm";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_auth/login")({
  validateSearch: z.object({
    next: z.string().optional(),
    // Why a Google or GitHub sign-in came back here (social.rs).
    signInError: z.string().optional(),
  }),
  head: () => ({ meta: seo({ title: "Log in" }) }),
  component: function Page() {
    const { next, signInError } = Route.useSearch();
    return <AuthForm intent="login" next={next} signInError={signInError} />;
  },
});
