import {
  BellIcon,
  BroadcastIcon,
  CheckCircleIcon,
  EnvelopeSimpleIcon,
  GlobeSimpleIcon,
  HardDrivesIcon,
  type Icon,
  InfoIcon,
  SlidersHorizontalIcon,
  UsersThreeIcon,
  XCircleIcon,
} from "@phosphor-icons/react";
import { createFileRoute } from "@tanstack/react-router";
import { AlertsSection } from "~/components/pyo/Alerts";
import { Badge } from "~/components/ui/Badge";
import { Switch } from "~/components/ui/Field";
import { Footnotes, Group, GroupedPage, Row, Section } from "~/components/ui/Grouped";
import { seo } from "~/lib/seo";
import { api, isMuted, NOTIFICATION_TOPICS, type NotificationTopic, usePyo } from "~/lib/pyo/store";

// What reaches you, and where. Topics filter the bell in the header (this
// browser only), and muted events still appear in the activity log. Alerts
// are the team's: its owners and admins send them to chat apps or a webhook.
export const Route = createFileRoute("/_app/$team/notifications")({
  head: () => ({ meta: seo({ title: "Notifications" }) }),
  component: () => (
    <GroupedPage title="Notifications">
      <Notifications />
    </GroupedPage>
  ),
});

const TOPIC_ICONS: Record<NotificationTopic, Icon> = {
  deploy_failed: XCircleIcon,
  deploy_succeeded: CheckCircleIcon,
  servers: HardDrivesIcon,
  domains: GlobeSimpleIcon,
  changes: SlidersHorizontalIcon,
  team: UsersThreeIcon,
};

function Notifications() {
  const s = usePyo();
  return (
    <>
      <Section label="Notify me about" icon={BellIcon}>
        <Group>
          {NOTIFICATION_TOPICS.map((t) => (
            <Row
              key={t.id}
              icon={TOPIC_ICONS[t.id]}
              title={t.label}
              subtitle={t.description}
              right={
                <Switch
                  ariaLabel={t.label}
                  checked={!isMuted(s, t.id)}
                  onChange={(on) => api.setNotificationTopic(t.id, on)}
                />
              }
            />
          ))}
        </Group>
        <Footnotes
          items={[
            { icon: InfoIcon, text: "These choose what the bell shows, in this browser. Muted events still show in Activity." },
          ]}
        />
      </Section>
      <Section label="Channels" icon={BroadcastIcon}>
        <Group>
          <Row icon={BellIcon} title="In-app" subtitle="The bell in the header." right={<Badge tone="success">On</Badge>} />
          <Row icon={EnvelopeSimpleIcon} title="Email" subtitle={`To ${s.user.email}`} right={<Badge>Not yet</Badge>} />
        </Group>
      </Section>
      <AlertsSection />
    </>
  );
}
