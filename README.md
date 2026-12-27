# OpenScholarTool

OpenScholarTool 是用 Rust 编写的本地 SOCKS5 和 HTTP CONNECT 代理，适合在已接入学术通道的网络中使用 Git、curl 和 Hugging Face CLI。默认使用 ScholarTool v2.0.0 的域名清单，结合域名分配规则和节点健康状态选择上游，只转发清单内域名的 443 端口。无需管理员权限，不修改 hosts、系统证书库、全局 Git 配置或系统代理。

[下载 Windows、Linux 或 macOS 版本](https://github.com/kenvix/OpenScholarTool/releases/latest) · [Docker Hub](https://hub.docker.com/r/kenvix/openscholartool) · [官方工具说明](https://scholartool.scholar.edu.cn/guide/download.html)

这是独立实现的社区项目。程序仅处理显式连接到本地代理的请求。停止服务后，其他应用的网络设置保持不变。

## 转发与公网回退

默认只转发域名清单中的 HTTPS 请求。两个开关可以独立使用，也可以组合使用。端口始终为 443，代理认证规则保持不变。

| 启动参数 | 清单内 | 清单外 | 通道建连失败 |
|---|---|---|---|
| 默认 | 学术通道 | 拒绝 | 返回错误 |
| --allow-all | 学术通道 | 学术通道 | 返回错误 |
| --fallback | 学术通道 | 公网直连 | 公网直连 |
| --allow-all --fallback | 先尝试学术通道 | 先尝试学术通道 | 公网直连 |

~~~powershell
.\openscholartool.exe serve --allow-all --fallback
.\openscholartool.exe run --fallback -- curl.exe -I https://example.org/
~~~

启用 --allow-all 后，程序跳过清单的读取、导出和匹配，domains 命令输出星号。清单文件即使不存在也不会创建。此模式会将清单外的请求一并交给学术通道，建议仅用于公开资源。

启用 --fallback 时，程序先通过独立的 TLS 连接检查目标在通道上能否通过证书验证，再建立业务隧道。无法取得地址池时，服务先使用公网并定期尝试恢复通道。直连使用系统 DNS，只连接公网地址，排除本机、内网和配置的通道网段。公网会看到客户端的出口地址。代理确认隧道建立后，后续 HTTP 状态码、TLS 握手失败或传输中断均不会触发请求重放。

JSON 配置项为 allow_all 和 fallback。也可以在 Compose 的 .env 中设置 SG_ALLOW_ALL=true、SG_FALLBACK=true。使用 run 时应采用与 serve 相同的回退设置，以便子进程加载同时包含公共根和 Scholar 根的证书包。

## 自定义域名清单

下载后解压，在可执行文件所在目录运行以下命令。首次执行时，程序会创建所需目录并导出完整的内置清单，已有文件会原样保留。

~~~powershell
.\openscholartool.exe --domains-file .\domains.txt domains
.\openscholartool.exe --domains-file .\domains.txt serve
~~~

清单采用 UTF-8 编码，每行填写一个完整域名。可以使用空行和 # 注释。程序忽略大小写、重复项和末尾的点，拒绝空清单、IP 地址和通配符。自定义清单替代内置清单，修改后重启服务。添加域名只改变本机的转发范围，通道服务端仍须支持该域名。

~~~text
# GitHub
github.com
raw.githubusercontent.com
~~~

参数优先级从高到低依次为命令行 --domains-file、环境变量 SG_DOMAINS_FILE、JSON 配置项 domains_file 和内置清单。JSON 中的相对路径以配置文件所在目录为准。诊断仅检查清单内的 sample_hosts。若没有交集，则检查按字母顺序排列的第一个域名。

## Docker Compose

在包含 compose.yaml 的目录运行以下命令。使用发布镜像时只需下载 [compose.yaml](https://github.com/kenvix/OpenScholarTool/blob/main/compose.yaml)。从源码构建时，在仓库根目录执行 docker compose up -d --build。

~~~powershell
docker compose pull
docker compose up -d --no-build
docker compose logs openscholartool
docker compose cp openscholartool:/data/domains.txt ./domains.txt
~~~

编辑本地清单后，执行以下命令更新容器中的文件。

~~~powershell
docker compose cp ./domains.txt openscholartool:/data/domains.txt
docker compose restart openscholartool
~~~

默认使用具名卷 ost-data 保存清单。也可以把 OST_DATA_DIR 设为宿主机目录，需确保容器用户 65532 对该目录有读写权限。容器内监听所有 IPv4 接口，Compose 只向宿主机回环地址发布端口。同一 Docker 网络内的其他容器也能访问代理，共享网络时建议配置认证。

把 .env.example 复制为 .env，按需设置参数。编辑 .env 后再次运行 docker compose up -d 使配置生效。

| 环境变量 | 默认值 | 用途 |
|---|---|---|
| OST_IMAGE | kenvix/openscholartool:latest | 镜像名称和标签 |
| OST_HTTP_PORT、OST_SOCKS_PORT | 7899、1080 | 宿主机端口 |
| SG_USERNAME、SG_PASSWORD | 空 | 两种代理共用的认证信息，须同时填写 |
| SG_DOH_ENDPOINT | https://doh.scholar.work/dns-query | 地址池查询服务 |
| SG_CHANNEL_CIDR | 205.164.0.0/16 | 通道 IPv4 地址段 |
| SG_DOH_TIMEOUT_SECONDS、SG_DIAL_TIMEOUT_SECONDS | 5、10 | 每轮解析和上游连接超时秒数 |
| SG_CACHE_TTL_SECONDS | 300 | 地址池刷新间隔秒数 |
| SG_MAX_CONNECTIONS | 256 | 最大并发连接数 |
| SG_SAMPLE_HOSTS | github.com,huggingface.co,registry-1.docker.io | 以逗号分隔的诊断域名 |

宿主机上的客户端可以使用本项目的 [roots.pem](https://github.com/kenvix/OpenScholarTool/blob/main/assets/roots.pem) 作为专用 CA 文件。例如在仓库根目录运行以下命令。

~~~powershell
curl.exe -q --proxy http://127.0.0.1:7899 --cacert .\assets\roots.pem --ssl-revoke-best-effort -I https://github.com/
~~~

## Docker Hub 只读反向代理

设置 `SG_REGISTRY_LISTEN=127.0.0.1:19082` 可启动独立的 HTTP 接口。容器中可用 `0.0.0.0:19082`，并将端口映射设为 `127.0.0.1:19082:19082`。此接口默认关闭，没有客户端认证。仅在受信任的网络中使用，不能与代理用户名和密码同时启用。

Nginx 向此接口发送 GET 或 HEAD，保留目标站点的 Host 和路径。认证请求使用 `auth.docker.io/token`，镜像请求使用 `registry-1.docker.io/v2/`，镜像层下载使用 Docker Hub 返回的受支持 CDN 地址。官方镜像的仓库路径和令牌 scope 均须包含 `library/`。Nginx 负责将认证地址改写为本站地址并处理镜像层重定向。

此接口使用独立的 Docker 域名白名单，只连接动态获取的学术节点。认证和镜像清单请求同时发往两个节点，若 1.1 秒后仍未收到有效响应，再向其他节点请求。镜像层下载先请求一个节点，等待 1.8 秒后再并行请求。遇到连接错误、超时或 HTTP 500、502、503、504 时重试。每个请求最多同时连接三个节点，最多尝试九次。收到有效响应后取消其余请求，符合分段条件的响应可在传输中恢复。普通 SOCKS5 和 CONNECT 连接不解析加密的 HTTP 内容。

## 镜像下载的并行分段

反向代理可将已终止 TLS 的 HTTP 下载请求转发至 `SG_REGISTRY_LISTEN`，并将 Host 设为目标站点。接口支持 Docker Hub、GitHub 发布文件和 Hugging Face 等指定站点。反向代理负责限制站点和方法、处理重定向及设置下载安全响应头。

同一上游主机和路径的并发下载共用一个调度器。调度器按活跃请求数分配连接份额，并结合分段重试和客户端接收速度调整额外并发。首个请求、后续分段、慢分段的备用请求和断点恢复都受同一上限约束。以默认配置为例，十个 Range 请求同时活跃时，各自使用一路上游连接。超过上限的请求排队等待。请求结束后自动归还份额。

调度器不依赖客户端 IP、User-Agent 或下载器类型。不同查询参数的请求只共享容量，各自保留原始地址、授权和响应内容。最后一个请求及其上游任务结束后，服务释放该文件的调度状态。`file scheduler` 日志中的 `clients` 表示本轮累计请求数，`peak` 表示同时占用的上游连接额度峰值，`cap` 表示上限。

对于长度至少为 4 MiB、有强 ETag 且支持字节范围的未压缩文件，服务端将一次 GET 请求或单个 Range 请求分成相邻区间。首段直接流式发送，后续区间按顺序交付。程序根据请求长度、分段耗时、重试情况和客户端接收速度调整并发。HEAD、小文件及不符合条件的响应沿用单流转发。

| 环境变量 | 默认值 | 说明 |
|---|---|---|
| SG_SEGMENT_NODES | 10 | 最多使用的学术节点数，设为 1 时仅使用首个响应节点 |
| SG_SEGMENT_PARALLELISM | 10 | 同一文件的上游并发上限，设为 1 时串行处理 |
| SG_SEGMENT_DIR | 系统临时目录 | Linux 下用于创建匿名临时文件的可写目录 |

两个数值参数的范围均为 1 至 10。每段最多 16 MiB，进程最多同时运行 48 个额外分段任务，每个节点最多 10 个。进程为分段预留的总容量上限为 384 MiB。Linux 优先使用匿名临时文件，文件句柄关闭后系统自动回收空间。内存备用缓冲区总量最多为 32 MiB。

每次分段请求都会核对 ETag、Content-Range 和长度。分段失败时，程序尝试从已交付数据的末尾继续单流传输。若文件版本改变或所有节点都无法提供剩余数据，程序终止传输，避免混合不同版本的内容。日志中的 `segments` 行记录分段数量、并发窗口和使用磁盘的分段数。

## SOCKS5 和 HTTP CONNECT 并行连接

两种代理默认共用学术节点的健康状态。程序按近期失败次数和 TLS 检查延迟选择节点，条件相近时优先使用按域名分配的节点。候选节点充足时，程序同时尝试建立两条连接。若等待 250 毫秒仍未成功，可再并行尝试第三个节点。连接失败时，程序会重新读取健康状态并补充候选节点。日志中的 `protocol` 表示代理协议，`attempts` 表示发起的学术节点连接尝试次数。

程序只将客户端数据交给首条成功建立的连接，并取消其余尝试。后台 TLS 检查反映节点对样例域名的可用性。隧道建立后，程序不会解密业务流量或自动重放请求。公网回退只在启用 `--fallback` 后生效，公网地址不参与并行连接。

## 节点健康检查

服务启动后会对每个学术节点执行 TLS 检查，使用配置中的第一个样例域名。启用 Docker Hub 接口后，程序还会分别检查 Registry 和认证服务的 HTTP 响应。Registry 返回正常的匿名认证挑战（401）时，程序视为可用。每轮检查结束后等待 15 秒，单次检查最多等待 6 秒。

程序分别记录各项服务的状态。连续失败两次后，只要还有其他可选节点，就暂停使用故障节点。检查成功后恢复使用。若 45 秒内没有新结果，节点会重新参与尝试。镜像层使用实际下载请求的响应头判断可用性。所有节点均不可用时，程序仍会在学术通道内尝试恢复。容器日志中的 `health` 行显示检查结果和耗时，`registry` 行显示响应状态、初始并发数及已发起的请求总数。

## Windows 源码构建

在项目目录打开 PowerShell 7，执行 cargo build --release --locked。首次使用时可创建配置，已有文件不会被覆盖。

```powershell
.\target\release\openscholartool.exe --config .\config.json init
.\target\release\openscholartool.exe --config .\config.json doctor
.\target\release\openscholartool.exe --config .\config.json serve
```

保持服务运行，在同一目录打开另一个终端。

```powershell
.\target\release\openscholartool.exe --config .\config.json run -- curl.exe -I https://github.com/
.\target\release\openscholartool.exe --config .\config.json run -- git ls-remote https://github.com/kenvix/OpenScholarTool.git HEAD
.\target\release\openscholartool.exe --config .\config.json run -- curl.exe --proxy socks5h://127.0.0.1:1080 -I https://huggingface.co/
```

按 Ctrl+C 停止服务。省略 `--config` 时使用系统用户配置目录下的 `OpenScholarTool/config.json`，没有文件时采用默认值。显式指定的文件必须存在，创建配置时除外。

## 代理与证书

- HTTP CONNECT 默认监听 `127.0.0.1:7899`，SOCKS5 默认监听 `127.0.0.1:1080`。SOCKS5 客户端需传域名，例如使用 socks5h。默认拒绝 IP 地址和清单外域名。`domains` 输出完整清单。
- 需要本机认证时，将 JSON 的 `auth` 设为包含 `username` 和 `password` 的对象。配置文件应仅供本人读取。`run` 将认证信息写入子进程的代理环境变量。`ca --proxy` 会输出含认证信息的代理地址，请勿将输出写入共享日志。
- `run` 在配置文件旁的 certs 目录生成 PEM，默认情况下，子进程使用仅含四张 Scholar 根证书的 roots.pem。`ca --dir PATH --powershell` 输出 PowerShell 环境变量赋值命令，使用另含 118 张公共根的 ca-bundle.pem。省略 `--powershell` 时输出 POSIX shell 语法。环境变量只对读取它们的客户端生效，已经运行的 Docker 守护进程需要单独配置。
- Windows 下直接运行 curl 时会显式传入证书文件，并使用 `--ssl-revoke-best-effort`。Schannel 无法取得吊销状态时仍可继续连接。Git 子进程使用 OpenSSL，要求 Git 构建支持该后端。Git 代理通过 `--config-env` 指定，子进程禁用凭据助手。推荐只访问公开资源，通道的 TLS 终点可以读取请求内容。

## 解析和转发

[官方发布页](https://scholartool.scholar.edu.cn/guide/download.html)的 v2.0.0 Windows 和 Linux amd64 文件内含相同的 838 个域名。assets 目录保存该版本的域名表、Scholar 根证书与 Mozilla 公共根证书快照。资源随程序编译，更新资源后需重新构建。

启动时通过二进制 DoH 查询地址池。每轮对不同后端分别建立 HTTPS 连接，选取最先返回有效通道地址的结果，最多三轮。默认仅接收 205.164.0.0/16 内的地址。去重并按字符串排序后，使用域名 SHA-256 摘要的首字节对地址数量取余。域名表初始化时预先计算首字节。首选地址无法连接时，在总时限内尝试其他池内地址。

`doctor` 和 `serve` 使用四张 Scholar 根证书检查 sample_hosts 对应地址的 TLS 证书链、域名和有效期。默认在检查失败时停止启动，开启公网回退后可以先使用直连。默认每 300 秒刷新一次地址池，地址变化后重新验证，刷新失败时保留上一次可用结果。业务流量由客户端验证 TLS，代理只转发 TCP 字节流。

Tokio 运行时默认最多同时处理 256 条连接。Linux 使用 splice 零拷贝转发，其他系统每个方向使用 64 KiB 缓冲区。握手、上游连接和成功回复分别计时。代理会先转发解析请求时预读的数据，并保留 TCP 半关闭语义。

## 构建与测试

```powershell
cargo build --release --locked
cargo test --release --locked
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked --test cli live_channel -- --ignored --nocapture
```

最后一项需要能访问学术通道，并安装 curl 和 Git。测试使用临时回环端口和测试账号，检查两种代理、清单外域名的拒绝状态、Hugging Face、Docker Registry 的认证响应及 Git 远程查询。


## 发行版本

[GitHub Releases](https://github.com/kenvix/OpenScholarTool/releases) 提供以下预编译程序。O3 优先考虑运行性能，Oz 优先减小程序体积。Linux 版本使用 glibc，嵌入式设备需同时核对指令集、字节序及系统 ABI。

| 系统 | 架构 | 优化选项 |
|---|---|---|
| Windows、macOS、Linux | x86_64 | O3 |
| Windows、macOS、Linux | ARM64 | O3、Oz |
| Linux | ARMv7 硬浮点、MIPS 和 MIPS64 的大端与小端版本 | O3、Oz |

推送 v 开头的语义化版本标签后，GitHub Actions 构建发行包及 Linux amd64、arm64 镜像。稳定版在 Docker Hub 同时发布版本号和 latest 标签。预发布版仅使用版本号。手动从 main 运行工作流时仅执行构建和测试。

