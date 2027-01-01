import { LockOutlined, UserOutlined } from "@ant-design/icons";
import { App as AntdApp, Button, Card, Form, Input, Typography } from "antd";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { login, type User } from "../api/client";
import styles from "./LoginPage.module.css";

interface LoginValues {
  username: string;
  password: string;
}

export default function LoginPage({ onSuccess }: { onSuccess: (user: User) => void }) {
  const { t } = useTranslation();
  const { message } = AntdApp.useApp();
  const [submitting, setSubmitting] = useState(false);

  async function submit(values: LoginValues) {
    setSubmitting(true);
    try {
      const result = await login(values.username, values.password);
      onSuccess(result.user);
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("loginFailed"));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className={styles.wrapper}>
      <Card className={styles.card}>
        <Typography.Title level={2}>{t("loginTitle")}</Typography.Title>
        <Form<LoginValues>
          layout="vertical"
          onFinish={(values) => {
            void submit(values);
          }}
          requiredMark={false}
        >
          <Form.Item
            name="username"
            label={t("username")}
            rules={[{ required: true, message: t("usernameRequired") }]}
          >
            <Input prefix={<UserOutlined />} autoComplete="username" />
          </Form.Item>
          <Form.Item
            name="password"
            label={t("password")}
            rules={[{ required: true, message: t("passwordRequired") }]}
          >
            <Input.Password prefix={<LockOutlined />} autoComplete="current-password" />
          </Form.Item>
          <Button type="primary" htmlType="submit" block loading={submitting}>
            {t("login")}
          </Button>
        </Form>
      </Card>
    </div>
  );
}
