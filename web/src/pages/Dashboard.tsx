import {
  CloudUploadOutlined,
  DeleteOutlined,
  DownloadOutlined,
  ReloadOutlined,
} from "@ant-design/icons";
import {
  App as AntdApp,
  Alert,
  Button,
  Card,
  Popconfirm,
  Progress,
  Space,
  Table,
  Upload,
  type UploadProps,
} from "antd";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  deleteFile,
  getNodeStatus,
  listFiles,
  type FileEntry,
  type NodeStatus,
} from "../api/client";
import { downloadFile } from "../download";
import { uploadFile, UploadError, type UploadStage } from "../uploader";
import NodeStatusCard from "../components/NodeStatusCard";
import PromotionModal from "../components/PromotionModal";

export default function Dashboard() {
  const { t, i18n } = useTranslation();
  const { message } = AntdApp.useApp();
  const [files, setFiles] = useState<FileEntry[]>([]);
  const [status, setStatus] = useState<NodeStatus | null>(null);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [statusLoading, setStatusLoading] = useState(true);
  const [uploading, setUploading] = useState(false);
  const [stage, setStage] = useState<UploadStage>("uploading");
  const [progress, setProgress] = useState(0);
  const [failedUpload, setFailedUpload] = useState<{ file: File; uploadId?: string } | null>(null);
  const [promoting, setPromoting] = useState(false);

  const refreshFiles = useCallback(async () => {
    setLoading(true);
    try {
      const result = await listFiles();
      setFiles(result.files);
      setNextCursor(result.nextCursor);
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("loadFailed"));
    } finally {
      setLoading(false);
    }
  }, [message, t]);

  const refreshStatus = useCallback(async () => {
    setStatusLoading(true);
    try {
      setStatus(await getNodeStatus());
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("loadFailed"));
    } finally {
      setStatusLoading(false);
    }
  }, [message, t]);

  useEffect(() => {
    void refreshFiles();
    void refreshStatus();
  }, [refreshFiles, refreshStatus]);

  useEffect(() => {
    const timer = window.setInterval(() => void refreshStatus(), 5000);
    return () => {
      window.clearInterval(timer);
    };
  }, [refreshStatus]);

  async function startUpload(file: File, options: { resume?: { uploadId: string } } = {}) {
    setUploading(true);
    setStage("hashing");
    setProgress(0);
    setFailedUpload(null);
    try {
      await uploadFile(file, setProgress, setStage, options);
      void message.success(t("uploadSuccess"));
      await Promise.all([refreshFiles(), refreshStatus()]);
    } catch (error) {
      setFailedUpload({
        file,
        uploadId: error instanceof UploadError ? error.uploadId : undefined,
      });
      void message.error(error instanceof Error ? error.message : t("uploadFailed"));
    } finally {
      setUploading(false);
    }
  }

  async function retryUpload() {
    if (!failedUpload) return;
    const { file, uploadId } = failedUpload;
    await startUpload(file, uploadId ? { resume: { uploadId } } : {});
  }

  const beforeUpload: NonNullable<UploadProps["beforeUpload"]> = (file) => {
    void startUpload(file);
    return false;
  };

  async function remove(file: FileEntry) {
    try {
      await deleteFile(file.id);
      void message.success(t("deleteSuccess"));
      await Promise.all([refreshFiles(), refreshStatus()]);
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("deleteFailed"));
    }
  }

  async function download(file: FileEntry) {
    try {
      await downloadFile(file);
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("downloadFailed"));
    }
  }

  async function loadMore() {
    if (!nextCursor) return;
    setLoading(true);
    try {
      const result = await listFiles(nextCursor);
      setFiles((current) => [...current, ...result.files]);
      setNextCursor(result.nextCursor);
    } catch (error) {
      void message.error(error instanceof Error ? error.message : t("loadFailed"));
    } finally {
      setLoading(false);
    }
  }

  const readOnly = status?.role !== "primary";
  const columns: NonNullable<import("antd").TableProps<FileEntry>["columns"]> = [
    { title: t("fileName"), dataIndex: "name", key: "name" },
    { title: t("fileSize"), dataIndex: "sizeBytes", key: "size", render: formatBytes },
    {
      title: t("uploadedAt"),
      dataIndex: "createdAt",
      key: "createdAt",
      render: (value: string) =>
        new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeStyle: "short" }).format(
          new Date(value),
        ),
    },
    {
      title: t("actions"),
      key: "actions",
      render: (_, file) => (
        <Space>
          <Button icon={<DownloadOutlined />} onClick={() => void download(file)}>
            {t("download")}
          </Button>
          <Popconfirm
            title={t("deleteConfirm")}
            onConfirm={() => void remove(file)}
            disabled={readOnly}
          >
            <Button danger disabled={readOnly} icon={<DeleteOutlined />}>
              {t("delete")}
            </Button>
          </Popconfirm>
        </Space>
      ),
    },
  ];

  return (
    <Space direction="vertical" size="large" style={{ width: "100%" }}>
      <NodeStatusCard
        status={status}
        loading={statusLoading}
        onPromote={() => {
          setPromoting(true);
        }}
      />
      {readOnly ? <Alert type="info" showIcon message={t("readOnly")} /> : null}
      <Card
        title={t("files")}
        extra={
          <Space>
            <Upload
              beforeUpload={beforeUpload}
              showUploadList={false}
              disabled={readOnly || uploading}
            >
              <Button
                type="primary"
                icon={<CloudUploadOutlined />}
                loading={uploading}
                disabled={readOnly}
              >
                {t("upload")}
              </Button>
            </Upload>
            <Button
              icon={<ReloadOutlined />}
              onClick={() => void Promise.all([refreshFiles(), refreshStatus()])}
            >
              {t("refresh")}
            </Button>
          </Space>
        }
      >
        {uploading ? <Alert type="info" showIcon message={t(stage)} /> : null}
        {failedUpload ? (
          <Alert
            type="error"
            showIcon
            message={t("uploadFailed")}
            action={
              <Space>
                <Button size="small" onClick={() => void retryUpload()} loading={uploading}>
                  {t("retry")}
                </Button>
                <Button
                  size="small"
                  onClick={() => void startUpload(failedUpload.file)}
                  disabled={uploading}
                >
                  {t("reupload")}
                </Button>
              </Space>
            }
          />
        ) : null}
        {uploading ? <Progress percent={progress} status="active" /> : null}
        <Table<FileEntry>
          rowKey="id"
          columns={columns}
          dataSource={files}
          loading={loading}
          pagination={false}
          locale={{ emptyText: t("emptyFiles") }}
          scroll={{ x: 800 }}
        />
        {nextCursor ? (
          <Button onClick={() => void loadMore()} loading={loading}>
            {t("loadMore")}
          </Button>
        ) : null}
      </Card>
      {status ? (
        <PromotionModal
          open={promoting}
          status={status}
          onCancel={() => {
            setPromoting(false);
          }}
          onSuccess={(updated) => {
            setStatus(updated);
            setPromoting(false);
          }}
        />
      ) : null}
    </Space>
  );
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes.toString()} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes;
  let unit = "B";
  for (const next of units) {
    if (value < 1024) break;
    value /= 1024;
    unit = next;
  }
  return `${value.toFixed(value >= 10 ? 1 : 2)} ${unit}`;
}
