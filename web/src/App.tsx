import { CloudOutlined, GlobalOutlined, LogoutOutlined } from "@ant-design/icons";
import { App as AntdApp, Button, ConfigProvider, Layout, Select, Space, Typography } from "antd";
import enUS from "antd/locale/en_US";
import zhCN from "antd/locale/zh_CN";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { logout, setToken, setUnauthorizedHandler, type User } from "./api/client";
import Dashboard from "./pages/Dashboard";
import LoginPage from "./pages/LoginPage";
import styles from "./App.module.css";

type Language = "zh" | "en";

export default function App() {
  const [language, setLanguage] = useState<Language>("zh");
  return (
    <ConfigProvider
      locale={language === "zh" ? zhCN : enUS}
      theme={{ token: { colorPrimary: "#2457d6", borderRadius: 10 } }}
    >
      <AntdApp>
        <Application language={language} onLanguageChange={setLanguage} />
      </AntdApp>
    </ConfigProvider>
  );
}

interface ApplicationProps {
  language: Language;
  onLanguageChange: (language: Language) => void;
}

function Application({ language, onLanguageChange }: ApplicationProps) {
  const { t, i18n } = useTranslation();
  const [user, setUser] = useState<User | null>(null);

  useEffect(() => {
    setUnauthorizedHandler(() => {
      setUser(null);
    });
    return () => {
      setUnauthorizedHandler(undefined);
    };
  }, []);

  async function signOut() {
    try {
      await logout();
    } finally {
      setToken(null);
      setUser(null);
    }
  }

  return (
    <Layout className={styles.page}>
      <Layout.Header className={styles.header}>
        <Space>
          <CloudOutlined className={styles.logo} />
          <Typography.Title level={3} className={styles.title}>
            {t("appName")}
          </Typography.Title>
        </Space>
        <Space>
          <GlobalOutlined />
          <Select<Language>
            aria-label={t("language")}
            value={language}
            options={[
              { value: "zh", label: "中文" },
              { value: "en", label: "English" },
            ]}
            onChange={(value) => {
              onLanguageChange(value);
              void i18n.changeLanguage(value);
              document.documentElement.lang = value === "zh" ? "zh-CN" : "en";
            }}
          />
          {user ? (
            <Button icon={<LogoutOutlined />} onClick={() => void signOut()}>
              {t("logout")}
            </Button>
          ) : null}
        </Space>
      </Layout.Header>
      <Layout.Content className={styles.content}>
        {user ? <Dashboard /> : <LoginPage onSuccess={setUser} />}
      </Layout.Content>
    </Layout>
  );
}
