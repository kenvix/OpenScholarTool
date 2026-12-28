# OpenScholarTool

OpenScholarTool 是一个用 Rust 编写的学术通道代理。它在本机提供 SOCKS5 和 HTTP CONNECT，也可以配合 Nginx 为 GitHub、Hugging Face 和 Docker Hub 提供只读下载服务。程序无需管理员权限，不改写系统 hosts、证书库或全局代理设置。

[下载预编译程序](https://github.com/kenvix/OpenScholarTool/releases/latest) · [Docker Hub](https://hub.docker.com/r/kenvix/openscholartool) · [官方工具说明](https://scholartool.scholar.edu.cn/guide/download.html)

这是独立的社区实现。使用前，请确认所在网络可以接入学术通道。通道的 TLS 终点能够读取请求内容，建议用于下载公开资源。

| 使用场景 | 从这里开始 |
| --- | --- |
| 在本机使用 Git、curl 或其他支持代理的程序 | [启动本地代理](#启动本地代理) |
| 在服务器上长期运行代理 | [使用 Docker Compose](#使用-docker-compose) |
| 让浏览器或下载器通过镜像站下载文件 | [部署只读镜像服务](#部署只读镜像服务) |

## 启动本地代理

在 [Releases](https://github.com/kenvix/OpenScholarTool/releases) 中选择对应系统和架构的压缩包。一般选 **O3**，存储空间有限的 ARM 或 MIPS 设备可选 **Oz**。Linux 版本使用 glibc，嵌入式设备还需匹配字节序和 ABI。

解压后进入可执行文件所在目录。以下示例使用 Windows PowerShell。Linux 和 macOS 用户将 `.\openscholartool.exe` 换成 `./openscholartool`，将 `curl.exe` 换成 `curl`。

**第一步，检查网络并启动服务。** 默认配置可以直接使用，无需先创建文件。

```powershell
.\openscholartool.exe doctor
.\openscholartool.exe serve
```

**第二步，保持服务运行，在另一个终端执行下载命令。** `run` 只给当前子进程设置代理和证书。按 Ctrl+C 可停止服务。

```powershell
.\openscholartool.exe run -- curl.exe -I https://github.com/
.\openscholartool.exe run -- git ls-remote https://github.com/kenvix/OpenScholarTool.git HEAD
```

其他应用可直接填写下表中的地址。选择 SOCKS5 时应让代理解析域名，例如使用 `socks5h`。默认只接受清单内域名的 443 端口。

| 类型 | 默认地址 |
| --- | --- |
| HTTP CONNECT | `http://127.0.0.1:7899` |
| SOCKS5 | `socks5h://127.0.0.1:1080` |

需要手动配置证书时，运行 `.\openscholartool.exe ca --dir .\certs --powershell` 导出 PEM 文件并查看环境变量。仅使用学术通道时选 `roots.pem`，同时使用公网回退时选 `ca-bundle.pem`。把证书文件指定给相应应用即可。已经运行的 Docker 守护进程不会继承新终端的环境变量。

### 选择转发范围

默认使用随程序发布的域名清单。若要自定义清单，执行以下命令。文件不存在时，程序会导出内置清单，文件已存在时，程序直接读取它。

```powershell
.\openscholartool.exe --domains-file .\domains.txt domains
.\openscholartool.exe --domains-file .\domains.txt serve
```

清单使用 UTF-8 编码，每行一个完整域名，可用 `#` 添加注释。自定义文件替代内置清单，修改后需重启。程序拒绝空清单、通配符和 IP 地址。添加域名后，上游通道也需要支持该站点。

| 启动方式 | 清单内域名 | 清单外域名 | 学术通道建连失败 |
| --- | --- | --- | --- |
| `serve` | 学术通道 | 拒绝 | 返回错误 |
| `serve --allow-all` | 学术通道 | 学术通道 | 返回错误 |
| `serve --fallback` | 学术通道 | 公网直连 | 公网直连 |
| `serve --allow-all --fallback` | 学术通道 | 学术通道 | 公网直连 |

`--allow-all` 会跳过清单读取和导出。`--fallback` 会使用系统 DNS 和公网出口，目标站点能看到公网出口地址。启用回退时也请使用 `run --fallback -- …`，以便子进程加载相应证书。回退只发生在隧道建立前。

需要持久化配置时，先执行 `.\openscholartool.exe --config .\config.json init`，编辑文件后执行 `.\openscholartool.exe --config .\config.json serve`。清单路径按命令行、`SG_DOMAINS_FILE`、JSON 的 `domains_file`、内置清单的顺序选取。

## 使用 Docker Compose

在解压目录运行以下命令，或单独下载 [compose.yaml](https://github.com/kenvix/OpenScholarTool/blob/main/compose.yaml) 和 [.env.example](https://github.com/kenvix/OpenScholarTool/blob/main/.env.example)。如需固定版本，在 `.env` 中填写 `OST_IMAGE=kenvix/openscholartool:0.3.3`。

```powershell
docker compose pull
docker compose up -d --no-build
docker compose logs --tail 50 openscholartool
```

默认只向宿主机回环地址发布代理端口。其他同网络容器也能访问代理，应使用受信任的 Docker 网络。容器以 UID 65532 运行，使用具名卷 `ost-data` 保存清单和证书。若将 `OST_DATA_DIR` 改成宿主机目录，请确保该用户可读写。

要修改清单，先执行 `docker compose cp openscholartool:/data/domains.txt ./domains.txt`。编辑完成后写回并重启。

```powershell
docker compose cp ./domains.txt openscholartool:/data/domains.txt
docker compose restart openscholartool
```

修改 `.env` 后，重新执行 `docker compose up -d --no-build`。从源码构建时，在仓库根目录执行 `docker compose up -d --build`。

| Compose 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `OST_IMAGE` | `kenvix/openscholartool:latest` | 指定镜像 |
| `OST_HTTP_PORT` / `OST_SOCKS_PORT` | 7899 / 1080 | 宿主机端口 |
| `SG_ALLOW_ALL` / `SG_FALLBACK` | false / false | 放宽清单限制或启用公网回退 |
| `SG_USERNAME` / `SG_PASSWORD` | 空 | 两种代理共用的账号与密码，须同时填写 |
| `SG_MAX_CONNECTIONS` | 256 | 最大并发连接数 |
| `SG_CACHE_TTL_SECONDS` | 300 | 学术节点地址池刷新间隔 |
| `SG_DOH_TIMEOUT_SECONDS` / `SG_DIAL_TIMEOUT_SECONDS` | 5 / 10 | 单轮解析与建连超时，单位为秒 |
| `SG_DOH_ENDPOINT` | `https://doh.scholar.work/dns-query` | 地址池查询服务 |
| `SG_CHANNEL_CIDR` | `205.164.0.0/16` | 允许使用的学术节点地址段 |
| `SG_SAMPLE_HOSTS` | `github.com,huggingface.co,registry-1.docker.io` | 逗号分隔的诊断域名 |

## 部署只读镜像服务

需要让普通浏览器、下载器或容器客户端共享服务时，可在 Nginx 后面启用独立的 HTTP 接口。Nginx 负责 HTTPS、访问控制、重定向和下载安全策略。OpenScholarTool 根据上游 Host 和路径发起 GET 或 HEAD 请求，处理节点选择、分段与恢复。此接口有独立的站点白名单，仅使用学术通道。

**该接口默认关闭，不提供客户端认证。** 只在受信任的网络中使用，不能与 `SG_USERNAME` 和 `SG_PASSWORD` 同时启用。直接运行时可设置 `SG_REGISTRY_LISTEN=127.0.0.1:19082`。使用 Compose 时，将以下内容保存为与 `compose.yaml` 同目录的 `compose.override.yaml`，再执行 `docker compose up -d --no-build`。

```yaml
services:
  openscholartool:
    ports:
      - "127.0.0.1:19082:19082"
    environment:
      SG_REGISTRY_LISTEN: "0.0.0.0:19082"
      SG_SEGMENT_DIR: "/data"
      SG_SEGMENT_NODES: "10"
      SG_SEGMENT_PARALLELISM: "10"
```

在宿主机上检查只读接口。默认模式下，未附带令牌时，Docker Hub 正常返回 `401` 和 `WWW-Authenticate`。

```powershell
curl.exe -i -H "Host: registry-1.docker.io" http://127.0.0.1:19082/v2/
```

### 只允许匿名访问公开资源

在上面的 Compose 覆盖文件中设置 `SG_STRIP_CLIENT_CREDENTIALS: "true"`，或在启动服务前设置同名环境变量。默认值为 `false`。此选项用于只读镜像接口，适用于 Docker Hub、GitHub 和 Hugging Face 等镜像请求。它不会解密独立的 SOCKS5 和 HTTP CONNECT 隧道。

请求头采用黑名单。代理会过滤常见认证、会话、API 密钥、客户端身份、代理控制字段及 Connection 指定的逐跳头，并拦截带常见令牌前缀的值。普通扩展头可以通过。跨站下载跳转仅携带下载和缓存协商所需的字段。黑名单无法识别所有自定义凭据，请勿将私密信息放在普通业务头中。

**URL 查询串会原样转发。** 代理不筛选参数名，也不重新排列重复参数。URL 中的令牌、密钥和签名会一同到达目标站点，请勿把个人凭据放进镜像链接。访问日志应省略查询串。Hugging Face 文件页带有 `download=true` 或 `download=1` 时，代理将路径中的 `/blob/` 转换为 `/resolve/` 并处理 Xet 下载跳转。也可以直接使用 `/resolve/` 链接。

Docker 的 `/v2/` 在本机返回 200。服务按仓库申请短期匿名只读授权，不使用客户端登录信息。此模式只支持公开镜像。Nginx 应关闭对外的令牌入口，清空 Authorization，清空 Cookie、代理认证及客户端身份头，并在跨站跳转时关闭原始请求头转发。访问日志应排除查询字符串、签名地址和认证头。保留官方镜像的 `library/` 路径改写即可，无需向用户返回认证挑战。

### 接入 Nginx

以下认证转发规则适用于默认模式。将反向代理指向 `http://127.0.0.1:19082`。如果 Nginx 也在独立容器中，请通过受信任的容器网络访问服务名和容器端口。对外开放前限制请求方法及目标域名，不要直接透传站点 Cookie、用户凭据或任意上游响应头。

| 请求类型 | Nginx 应处理的内容 |
| --- | --- |
| GitHub 与 Hugging Face 文件 | 解析目标 Host 和路径，保留 Range、If-Range 与查询参数。仅跟随允许的下载域名，强制附件下载并禁用脚本执行 |
| Docker Hub 认证 | 将认证地址改写到本站，再转发至 `auth.docker.io/token` |
| 镜像清单 | 将 `/v2/` 请求转发至 `registry-1.docker.io`，保留媒体类型和 Bearer 认证 |
| 镜像层 | 检查重定向域名后再访问 CDN，不向 CDN 转发仓库认证信息 |

例如用户拉取 `mirror.example.org/mysql` 时，镜像路径应为 `/v2/library/mysql/manifests/latest`，令牌范围应为 `repository:library/mysql:pull`。已有命名空间的镜像保留原路径。

### 下载器开多少线程合适

建议先使用单连接。对于至少 4 MiB、具备强 ETag 且支持字节范围的未压缩文件，服务端会把下载范围拆成相邻区间，先发送首段，再按顺序交付其余分段。若下载器自行发送多个 Range 请求，服务端会在同一文件的活跃请求之间分配额度。

默认情况下，一个下载请求最多可用 10 路连接。10 个 Range 请求同时活跃时，每个请求可以直接传输自己的区间。超过上限的请求排队等待。调度器以主机和路径分组，即使签名参数不同也共用额度。各请求单独使用自己的授权和响应内容。下载结束后，程序释放调度状态。

| 接口环境变量 | 默认值 | 调整方法 |
| --- | --- | --- |
| `SG_SEGMENT_PARALLELISM` | 10 | 同一文件的上游并发上限，取值 1 至 10。设为 1 时串行处理 |
| `SG_SEGMENT_NODES` | 10 | 最多使用的节点数，取值 1 至 10。设为 1 时仍可在单节点并行下载 |
| `SG_SEGMENT_DIR` | 系统临时目录 | Linux 匿名文件所在目录，容器建议使用可写的 `/data` |

程序根据客户端接收速度、分段耗时和重试调整并发。每段最多 16 MiB，全进程最多同时运行 48 个额外分段任务，每个节点最多 10 个。分段预留容量上限为 384 MiB，备用内存缓冲上限为 32 MiB。Linux 优先使用匿名临时文件，最后一个句柄关闭后由系统回收。

分段响应必须匹配预期的 ETag、Content-Range 和长度。分段失败后，程序尝试从已交付的位置恢复单流传输。若版本已经改变，或所有上游都无法提供剩余内容，程序会结束传输，以免拼接不同版本的文件。

### 使用 Unix socket

将同一个专用目录挂载到两个容器的 `/run/ost`。目录由 OpenScholarTool 用户（容器内 UID 65532）持有，权限设为 `0750`。Nginx 可只读挂载该目录，工作进程需有权访问权限为 `0660` 的套接字。

```yaml
services:
  gateway:
    volumes:
      - ./run:/run/ost
    environment:
      SG_REGISTRY_LISTEN: unix:/run/ost/mirror.sock
      SG_SOCKS_SOCKET: /run/ost/socks5.sock
      SG_HTTP_SOCKET: /run/ost/connect.sock
      SG_DISABLE_TCP: "true"
      SG_STRIP_CLIENT_CREDENTIALS: "true"
```

设置 `SG_DISABLE_TCP=true` 后，服务仅监听 Unix socket，请移除 Compose 中的端口映射。至少需要配置一个套接字。默认情况下，SOCKS5 和 HTTP CONNECT 仍保留 TCP 监听。镜像反代可在原来的 location 中使用以下配置，保留原有目标主机和访问控制规则。

```nginx
proxy_pass http://unix:/run/ost/mirror.sock:$request_uri;
```

安装了 `socks_pass` 扩展的 Nginx 也可以直接通过 SOCKS5 访问清单内的 HTTPS 站点。此时由 Nginx 与目标站点协商 TLS，镜像入口的凭据过滤和分段调度不参与处理。

```nginx
location / {
    proxy_pass https://github.com;
    proxy_ssl_server_name on;
    proxy_ssl_verify on;
    proxy_ssl_trusted_certificate /etc/ssl/certs/ca-certificates.crt;
    socks_pass socks5://unix:/run/ost/socks5.sock;
}
```

## 节点选择与故障排查

SOCKS5 和 HTTP CONNECT 建立隧道时，通常同时尝试两个候选节点，等待 250 毫秒后仍未成功可追加第三个。程序仅向最先成功的连接发送客户端数据。隧道建立后由客户端校验 TLS，代理不会解密流量或重放请求。服务端分段下载只适用于上面的只读镜像接口。

服务启动时通过 DoH 获取节点并验证样例域名。后台每轮检查结束后等待 15 秒，单次检查最多等待 6 秒。隧道使用首个样例域名做 TLS 检查。启用镜像接口后，程序还会独立检查 Registry 和认证服务的 HTTP 响应。某项服务连续失败两次后，只要还有可用节点，程序就暂时跳过故障节点。检查成功后恢复使用，45 秒未更新的状态将重新参与尝试。

| 现象 | 检查方法 |
| --- | --- |
| 无法启动或连接 | 先执行 `doctor`，检查学术网络、样例域名、端口占用和清单路径 |
| 证书验证失败 | 检查应用使用的 PEM 文件及回退设置。不要关闭证书校验 |
| 镜像拉取返回 401 | 区分正常的入口认证挑战和清单读取失败，检查认证地址及仓库范围 |
| 下载变慢或中断 | 查看 `health` 中的节点状态和延迟、`segments` 中的并发窗口及恢复位置 |
| 多线程未提速 | 查看 `file scheduler` 的累计请求数 `clients`、峰值 `peak` 和上限 `cap`。若前置网关没有转发请求，服务端调度器无法处理该请求 |

## 源码构建与发行

使用支持 Rust 2024 的稳定工具链，在仓库根目录执行以下命令。

```powershell
cargo build --release --locked
cargo test --release --locked
```

运行真实通道测试还需安装 curl 和 Git，并接入学术网络。

```powershell
cargo test --release --locked --test cli live_channel -- --ignored --nocapture
```

[发布工作流](https://github.com/kenvix/OpenScholarTool/actions/workflows/release.yml) 为 Windows、macOS 和 Linux 构建 x86_64 与 ARM64 版本，另提供 Linux ARMv7 硬浮点、MIPS 和 MIPS64 大小端版本。ARM 与 MIPS 同时提供 O3 和 Oz。推送版本标签后，CI 先创建或更新 GitHub Release。每个目标完成构建和相应测试后立即上传自己的压缩包。Docker Hub 的架构标签分别发布，amd64 和 arm64 镜像就绪后即合并为版本标签，稳定版同时更新 `latest`。
