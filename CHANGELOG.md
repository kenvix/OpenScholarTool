## OpenScholarTool v0.3.0

本版新增只读镜像下载服务，并为本地代理和镜像服务加入独立的节点健康检查。

- **本地代理**　SOCKS5 和 HTTP CONNECT 并行尝试多个学术节点，只向选中的连接发送客户端数据。
- **镜像服务**　可通过 Nginx 接入 GitHub、Hugging Face 和 Docker Hub。默认关闭，需要单独配置访问控制。
- **并行下载**　同一文件的多个 Range 请求共享并发额度。服务器根据下载速度和重试情况调整分段，支持单节点和多节点并行。
- **断点恢复**　校验文件版本和字节范围，分段失败时尝试从已发送位置恢复。Linux 优先使用匿名临时文件。

### 升级

本机用户可直接替换可执行文件，沿用已有代理配置。Compose 用户可将 `OST_IMAGE` 设为 `kenvix/openscholartool:0.3.0`，再执行 `docker compose pull` 和 `docker compose up -d --no-build`。

[使用与部署指南](https://github.com/kenvix/OpenScholarTool/blob/v0.3.0/README.md) · [与 v0.2.0 比较](https://github.com/kenvix/OpenScholarTool/compare/v0.2.0...v0.3.0)
