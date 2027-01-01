import { App as AntdApp, Alert, Form, Input, Modal } from "antd";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { promoteNode, type NodeStatus } from "../api/client";

interface Props {
  open: boolean;
  status: NodeStatus;
  onCancel: () => void;
  onSuccess: (status: NodeStatus) => void;
}

export default function PromotionModal({ open, status, onCancel, onSuccess }: Props) {
  const { t } = useTranslation();
  const { message } = AntdApp.useApp();
  const [form] = Form.useForm<{ token: string }>();
  const [submitting, setSubmitting] = useState(false);

  async function submit({ token }: { token: string }) {
    setSubmitting(true);
    try {
      const updated = await promoteNode(status, token);
      void message.success(t("promoteSuccess"));
      onSuccess(updated);
      form.resetFields();
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("promoteFailed"));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Modal
      open={open}
      title={t("promoteTitle")}
      okText={t("promote")}
      cancelText={t("cancel")}
      okButtonProps={{ danger: true, loading: submitting }}
      onOk={() => {
        form.submit();
      }}
      onCancel={onCancel}
    >
      <Alert type="warning" showIcon message={t("promoteWarning")} />
      <p>{t("promoteConfirmation", { cluster: status.clusterId, epoch: status.epoch })}</p>
      <Form
        form={form}
        onFinish={(values) => {
          void submit(values);
        }}
        layout="vertical"
        preserve={false}
      >
        <Form.Item
          name="token"
          label={t("promoteToken")}
          rules={[{ required: true, message: t("promoteTokenRequired") }]}
        >
          <Input.Password autoComplete="off" />
        </Form.Item>
      </Form>
    </Modal>
  );
}
