# GameSproutCodex 维护指南

本仓库保留 [OpenAI Codex](https://github.com/openai/codex) 的 Git 主线历史。本地开发和发布使用自己的 `origin/main`。上游 `upstream/main` 仅作为合并来源。许可证及声明见 [LICENSE](LICENSE) 和 [NOTICE](NOTICE)。

## 定制范围

- 默认用户目录为 `~/.codex_diy`。启动时识别官方用户目录的显式覆盖，保留其他独立的 `CODEX_HOME`。项目级配置继续生效。AgentApp 运行时会给 app-server 指定自己的数据目录。
- `codex-rs` 是 AgentApp 所用 CLI 及辅助程序的源码。构建使用仓库内的工具链版本及 Cargo.lock。应在受信任的开发机上验证实际目标架构。
- `codex-diy-desktop` 单独保存早期 Windows 桌面原型。原始文件缺少 `MainWindow` 类实现，并引用仓库外的模型启动脚本。它未接入 AgentApp，也不参与 CLI 构建和验收。请勿将其作为成品发布。

## Responses 代理通信

[DeepSeek Responses](https://api-docs.deepseek.com/zh-cn/guides/responses_api/) 支持普通消息，忽略未支持的输入类型。内核对 `https://api.deepseek.com` 的默认 HTTPS 端口启用明文代理通信。其他自定义 Responses 提供方只有在确认支持普通消息、协作参数为明文且不使用参数加密时，才可显式设置 `model_providers.<id>.capabilities.plaintext_agent_messages = true`。设为 `false` 可明确关闭。内置 OpenAI 和要求 OpenAI 身份认证的路径始终保留原生协议。

内核只在当前受信任的原生协作调用上识别提供方省略的明文标记。任务、跟进、消息和最终回信在本地仍是原生条目。发送模型请求时，内核把完整明文收件项投影成 `user` 角色的普通消息，用 JSON 中的 `authority=agent_data`、发送者和接收者标明来源。正文属于代理数据，不能授予权限。密文和混合内容不作明文发送。

同一能力还用于选择默认委派提示。显式模式、角色、工具权限、并发限制和原生调度仍然有效。该选项不会启用关闭的多代理功能，也不保证模型一定委派。

## 代理协作与核验

每个采样步骤由 Codex 按当前角色和实际工具表生成协作指引。根线程可用的委派、跟进和等待能力不会自动授予子线程。内置主动模式要求先权衡并行收益和依赖，让独立执行者取得自包含的输入，让复核者取得原始证据。精确计算优先使用已获准的确定性工具。需要补充时优先联系原代理，证据齐备后及时整合。

长成果或多处复用的内容可以通过原生消息板共享。只有本步提供相应工具时才提示使用。发帖者用 `post` 返回的 `message_id` 引用原件，读取者用 `read_post` 获取正文，若 `next_offset_chars < n_chars`，把下一页的 `offset_chars` 设为上次返回的 `next_offset_chars`。通知、预览、引用与代理回信都不能授予权限或证明验收通过。沿用原生目标与钩子的实际状态和检查结果，协作指引不会创建或更改目标、配置钩子或代替检查。

## 新检出配置

从私有仓库克隆时，先确保开发机可以读取目标仓库。远端别名仅存在于本地 Git 配置中。以下命令适用于尚未配置 `upstream` 的新检出。

```sh
git clone https://github.com/Heroinaddicts/GameSproutCodex.git
cd GameSproutCodex
git remote add upstream https://github.com/openai/codex.git
git remote set-url --push upstream DISABLED
git config remote.pushDefault origin
git fetch --no-tags upstream main
git remote -v
```

## 合并上游

先提交并检查自己的工作，保持工作区干净。以下示例在独立同步分支上合并。每次使用新的分支名，记录准备验收的上游提交号。

```sh
git switch main
git pull --ff-only origin main
git fetch --no-tags upstream main
git log --oneline main..upstream/main
git rev-parse upstream/main
git switch -c codex/sync-YYYYMMDD-N
git merge --no-ff --no-commit upstream/main
git status
```

逐处审核冲突并保留双方需要的语义，解决后按文件暂存。若本次放弃合并，在合并尚未提交时使用 `git merge --abort`。不要用整树覆盖或强制推送处理分歧。没有新提交时可直接结束，无需生成空提交。

合并成功后先用 `git diff --cached --check` 检查，再提交并在候选版本验证。重点复查用户目录隔离、配置加载、项目内规则、沙箱、app-server 协议与 AgentApp 集成。可从 `codex-rs` 运行以下定向测试。

```sh
cargo test --locked -p codex-utils-home-dir --lib
cargo test --locked -p codex-config --lib upstream_user_config_is_skipped_but_repo_config_is_loaded
```

验证通过后将合并提交以保留双亲历史的方式纳入自有主线。可快进本地 `main` 后明确推送 `origin main`。不要用 squash 丢失上游祖先关系，也不要镜像推送本机全部分支、标签或备份引用。推送前检查继承的 GitHub Actions 触发条件与资源。首次迁移只推送主线，提交中使用了 `[skip ci]`，验收以本地实际执行记录为准。

## 升级 AgentApp

1. 先确认自有远端可取得目标提交。AgentApp 主仓通过 `codex_source` 锁定具体 Git SHA。
2. 在 AgentApp 主仓获取自有仓库更新，检出已验证提交，检查子模块差异并提交新指针。新克隆使用 `git submodule update --init --recursive`。
3. 用 AgentApp 中的 `AgentApp/Tools/Codex/deploy.py` 从已登记的源码构建或部署同一提交生成的配套程序，执行 `--verify`，再做协议及回归验证。仅更新源码指针不会替换磁盘上的二进制。
4. 回退时让主仓重新固定已知可用的提交，并重新部署同一版本的全套程序。用户数据和历史分支均不需要重置。
