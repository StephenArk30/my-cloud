#!/usr/bin/env bash
# Require confirmation before weakening quality controls or suppressing diagnostics.
set -euo pipefail

input="$(cat)"
tool_name="$(printf '%s' "$input" | jq -r '.tool_name // empty')"
case "$tool_name" in
  Edit | Write | MultiEdit) ;;
  *) exit 0 ;;
esac

file_path="$(printf '%s' "$input" | jq -r '.tool_input.file_path // empty')"
content="$(printf '%s' "$input" | jq -r '
  .tool_input.content //
  .tool_input.new_string //
  (.tool_input.edits // [] | map(.new_string) | join("\n")) //
  empty
')"
project_dir="${CODEBUDDY_PROJECT_DIR:-$PWD}"
rel_path="$file_path"
if [[ "$file_path" == "$project_dir/"* ]]; then
  rel_path="${file_path#"$project_dir"/}"
fi

ask() {
  jq -n --arg reason "$1" '{
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "ask",
      permissionDecisionReason: $reason
    }
  }'
  exit 0
}

guard_files=(
  package.json Cargo.toml rustfmt.toml eslint.config.js vite.config.ts
  tsconfig.json tsconfig.app.json tsconfig.node.json .prettierrc.json
  .lintstagedrc.json commitlint.config.cjs check_coverage.py coverage.sh audit.toml
  .gitleaks.toml .prettierignore
)
for guarded in "${guard_files[@]}"; do
  if [[ "$rel_path" == "$guarded" || "$rel_path" == */"$guarded" ]]; then
    ask "正在修改质量基线文件 $rel_path；如需放宽检查，必须先获得用户明确批准。"
  fi
done
if [[ "$rel_path" == .husky/* || "$rel_path" == .codebuddy/* || "$rel_path" == .github/workflows/* ]]; then
  ask "正在修改质量门禁或 AI 权限配置 $rel_path；必须先获得用户明确批准。"
fi

if printf '%s' "$content" | grep -Eq '@ts-ignore'; then
  ask "检测到 @ts-ignore；请修复类型错误，不要静默抑制。"
fi
if printf '%s' "$content" | grep -Eq '@ts-expect-error[[:space:]]*$'; then
  ask "检测到无理由的 @ts-expect-error；必须写明原因。"
fi
if printf '%s' "$content" | grep -E 'eslint-disable(-next-line|-line)?([[:space:]]|$)' | grep -vq -- '--'; then
  ask "检测到无理由的 eslint-disable；请修复问题或写明原因。"
fi
if [[ "$rel_path" == *.ts || "$rel_path" == *.tsx ]]; then
  if printf '%s' "$content" | grep -Eq '(:[[:space:]]*any([^A-Za-z]|$)|as[[:space:]]+any([^A-Za-z]|$)|<[[:space:]]*any[[:space:]]*>)'; then
    ask "检测到显式 any；请使用准确类型或 unknown。"
  fi
fi
if [[ "$rel_path" == *.rs ]] && printf '%s' "$content" | grep -Eq '#!?\[allow\('; then
  ask "检测到 Rust lint allow；请修复代码或先获得用户批准。"
fi

exit 0
