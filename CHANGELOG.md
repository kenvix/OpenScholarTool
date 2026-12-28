## OpenScholarTool v0.3.3

- HTTP CONNECT、SOCKS5 和镜像反代均可通过 Unix socket 连接。
- 设置 `SG_DISABLE_TCP=true` 即可关闭所有 TCP 监听，默认保留 TCP 兼容性。
- [Nginx 配置示例](https://github.com/kenvix/OpenScholarTool/blob/v0.3.3/README.md#使用-unix-socket)涵盖镜像反代和 `socks_pass`。

Docker 镜像为 `kenvix/openscholartool:0.3.3`。

## OpenScholarTool v0.3.2

- Hugging Face 带有 `download=true` 或 `download=1` 的文件页自动使用下载路径，保留 Xet 签名链接与断点续传。
- 镜像请求原样转发 URL 查询串，包括重复参数、空值和签名。请勿在 URL 中放置个人凭据。
- 请求头改用黑名单，拦截常见认证、会话、客户端身份及逐跳头，保留普通扩展头。公开镜像站建议开启 `SG_STRIP_CLIENT_CREDENTIALS=true`。
- 各平台构建完成后分别追加发行包。Docker Hub 的两个架构独立发布，无需等待 macOS 构建。

### 升级

将 Compose 镜像固定为 `kenvix/openscholartool:0.3.2`，再执行 `docker compose pull` 和 `docker compose up -d --no-build`。从 v0.3.0 升级时，可参考[匿名镜像配置](https://github.com/kenvix/OpenScholarTool/blob/v0.3.2/README.md#只允许匿名访问公开资源)。

[构建进度](https://github.com/kenvix/OpenScholarTool/actions/workflows/release.yml) · [与 v0.3.0 比较](https://github.com/kenvix/OpenScholarTool/compare/v0.3.0...v0.3.2)

## OpenScholarTool v0.3.1

只读镜像接口新增可选的匿名访问模式。设置 `SG_STRIP_CLIENT_CREDENTIALS=true` 后，代理只转发下载所需的请求头，按站点筛选查询参数，并自行申请 Docker Hub 的匿名只读授权。客户端即使已经登录，也只能通过该模式访问公开镜像。

匿名模式下，`/v2/` 在本机直接返回 200，避免等待上游认证响应导致 Docker 连接超时。普通 SOCKS5 和 HTTP CONNECT 隧道保持透明转发。

### 升级

Compose 用户可将 `OST_IMAGE` 设为 `kenvix/openscholartool:0.3.1`，再执行 `docker compose pull` 和 `docker compose up -d --no-build`。匿名模式默认关闭，已有部署需在服务的环境变量中显式开启，并关闭 Nginx 对外的令牌入口。

[使用与部署指南](https://github.com/kenvix/OpenScholarTool/blob/v0.3.1/README.md) · [与 v0.3.0 比较](https://github.com/kenvix/OpenScholarTool/compare/v0.3.0...v0.3.1)

## OpenScholarTool v0.3.0

本版新增只读镜像下载服务，并为本地代理和镜像服务加入独立的节点健康检查。

- **本地代理**　SOCKS5 和 HTTP CONNECT 并行尝试多个学术节点，只向选中的连接发送客户端数据。
- **镜像服务**　可通过 Nginx 接入 GitHub、Hugging Face 和 Docker Hub。默认关闭，需要单独配置访问控制。
- **并行下载**　同一文件的多个 Range 请求共享并发额度。服务器根据下载速度和重试情况调整分段，支持单节点和多节点并行。
- **断点恢复**　校验文件版本和字节范围，分段失败时尝试从已发送位置恢复。Linux 优先使用匿名临时文件。

### 升级

本机用户可直接替换可执行文件，沿用已有代理配置。Compose 用户可将 `OST_IMAGE` 设为 `kenvix/openscholartool:0.3.0`，再执行 `docker compose pull` 和 `docker compose up -d --no-build`。

[使用与部署指南](https://github.com/kenvix/OpenScholarTool/blob/v0.3.0/README.md) · [与 v0.2.0 比较](https://github.com/kenvix/OpenScholarTool/compare/v0.2.0...v0.3.0)
