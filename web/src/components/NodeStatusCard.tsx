import { CloudServerOutlined } from "@ant-design/icons";
import { Alert, Button, Card, Descriptions, Tag, Typography } from "antd";
import { useTranslation } from "react-i18next";
import type { NodeStatus } from "../api/client";

interface Props {
  status: NodeStatus | null;
  loading: boolean;
  onPromote: () => void;
}

export default function NodeStatusCard({ status, loading, onPromote }: Props) {
  const { t, i18n } = useTranslation();
  if (!status) return <Card title={t("nodeStatus")} loading={loading} />;

  const items = [
    {
      key: "role",
      label: t("role"),
      children: <Tag color={status.role === "primary" ? "green" : "blue"}>{t(status.role)}</Tag>,
    },
    { key: "epoch", label: t("epoch"), children: status.epoch },
    { key: "applied", label: t("appliedSeq"), children: status.appliedSeq },
    { key: "primary", label: t("primarySeq"), children: status.primarySeq },
    {
      key: "lag",
      label: t("lag"),
      children: <Tag color={status.lagSeq > 0 ? "orange" : "green"}>{status.lagSeq}</Tag>,
    },
    {
      key: "sync",
      label: t("lastSync"),
      children: status.lastSyncAt
        ? new Intl.DateTimeFormat(i18n.language, {
            dateStyle: "short",
            timeStyle: "medium",
          }).format(new Date(status.lastSyncAt))
        : t("never"),
    },
  ];

  return (
    <Card
      title={
        <span>
          <CloudServerOutlined /> {t("nodeStatus")}
        </span>
      }
      extra={
        status.role === "replica" ? (
          <Button danger onClick={onPromote}>
            {t("promote")}
          </Button>
        ) : null
      }
    >
      <Descriptions items={items} column={{ xs: 1, sm: 2, md: 3 }} />
      {status.lastError ? (
        <Alert type="error" showIcon message={t("syncError")} description={status.lastError} />
      ) : null}
      <Typography.Text type="secondary">{status.clusterId}</Typography.Text>
    </Card>
  );
}
