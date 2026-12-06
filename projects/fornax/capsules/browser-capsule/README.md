# browser-capsule

一个独立的 Rust 项目：**`BrowserCapsule::create()`** 在 rootless Podman 容器里启动 Chromium，并返回一个可直接操作的 handle。

宿主通过 Chrome DevTools Protocol（CDP）导航、截图和输入。BrowserCapsule 不提供 shell 和文件传输。

```
宿主
  └─ browser_capsule::BrowserCapsule
       └─ CDP（WebSocket + HTTP，127.0.0.1:<随机端口>）
            ▼
          Podman 容器
            └─ Chromium --headless=new --remote-debugging-port=9222
```

容器共享宿主内核，不是硬安全边界；对抗性代码请用 microVM。

**已知边界：CDP 端口没有认证。** `create()` 把 Chromium 的 DevTools 端点发布在
`127.0.0.1:<随机端口>`，而 Chromium 的 `--remote-debugging-port` 只能指定地址和端口，没有
任何要求凭据的选项。loopback 不是按进程隔离的命名空间：同机的任何本地账户都能连
`127.0.0.0/8`，扫到该端口的进程就能用 `Runtime.evaluate`、`Page.navigate`、
`Network.getAllCookies` 读取这个胶囊访问过的页面与其中的会话 Cookie，并接管浏览器。

要关掉它需要一跳**能够**认证的转发（镜像里 `images/browser-capsule/entrypoint.sh` 现在用
`socat` 原样转发，可以改成带 token 校验的转发并发布那一层），或把胶囊跑在专用的单用户宿主/
账户上。在此之前：只在「本机其它账户可信」的宿主上运行，并且不要让它访问会话状态属于真实
用户的页面。对照做法见 [`../linux-capsule`](../linux-capsule) 的 sidecar 端口，它带 bearer token。

## 目录

```
capsules/browser-capsule/
  Cargo.toml                     # 独立 workspace
  src/lib.rs                     # BrowserCapsule / Input
  src/cdp.rs                     # CDP 客户端
  src/podman.rs                  # Podman CLI 后端
  src/bin/browsercapsule.rs      # demo 命令行
  images/browser-capsule/        # Chromium 镜像
  install.sh                     # 宿主机安装、subuid、镜像构建
```

## 安装

普通用户执行：

```bash
cd projects/fornax/capsules/browser-capsule
./install.sh
```

它会：

1. 安装 `podman`、`uidmap`、`slirp4netns`、`fuse-overlayfs`；
2. 配置并验证 rootless `subuid/subgid`；
3. 构建 `localhost/browser-capsule:1`（Debian + Chromium）；
4. 启动临时容器，检查 CDP `/json/version`。

常用选项：

```bash
./install.sh --rebuild
./install.sh --skip-packages
./install.sh --skip-image
./install.sh --linger
```

如果 Docker Hub 不可达（连接被 reset），用可访问的镜像源构建：

```bash
BASE_IMAGE=docker.m.daocloud.io/library/debian:bookworm-slim ./install.sh
# 或
BASE_IMAGE=docker.1ms.run/library/debian:bookworm-slim ./install.sh
```

如果 Debian apt 下载也慢，再加一个 apt 镜像：

```bash
BASE_IMAGE=docker.m.daocloud.io/library/debian:bookworm-slim \
DEBIAN_MIRROR=mirrors.tuna.tsinghua.edu.cn \
./install.sh
```

也可以先 `podman pull` 这些镜像验证网络，再执行 install.sh。

## 验证

```bash
cargo run --bin browsercapsule -- demo --url https://example.com
# 用 install.sh --image <tag> 构建的镜像：
cargo run --bin browsercapsule -- demo --image <tag>
```

demo 会：

- 创建容器并导航到页面；
- 保存一张截图（`--out-dir` 指定目录，默认系统临时目录；文件名带进程号与时间后缀，不会覆盖已有文件，也不会跟随预先存在的符号链接）；
- 点击、输入文本、按 Return；
- 再保存一张截图（同上）；
- 关闭并删除容器。

这些都是人工步骤，没有自动门禁：`install.sh` 的冒烟测试只启动容器并 `curl
/json/version`（缺 `curl`/`python3` 时会打印 `skipping smoke test` 后继续），
`scripts/check-all.sh` 对该 crate 只跑 `cargo fmt/clippy/test/deny`。`cargo test` 里
唯一驱动完整 CDP 会话（`/json/list` → `navigate` → `screenshot` → `input`）的用例是
`#[ignore]`。可以这样手工跑它：

```bash
# 1. 起一个容器并读出宿主端口
PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
NAME="browser-capsule-live-$$"
CID="$(podman run -d --rm --name "$NAME" -p "127.0.0.1:${PORT}:9223" localhost/browser-capsule:1)"

# 2. 等 CDP 就绪后跑活体会话用例
for _ in $(seq 1 350); do
    curl -fsS "http://127.0.0.1:${PORT}/json/version" >/dev/null 2>&1 && break
    sleep 0.1
done
BROWSER_CAPSULE_TEST_CDP_PORT="$PORT" cargo test --lib -- --ignored live_

# 3. 清理
podman rm -f "$CID"
```

## 库用法

```rust
use browser_capsule::{BrowserCapsule, Input};

#[tokio::main]
async fn main() -> browser_capsule::Result<()> {
    let capsule = BrowserCapsule::create().await?;
    capsule.navigate("https://example.com").await?;

    let png = capsule.screenshot().await?;
    std::fs::write("page.png", &png)?;

    capsule.input(Input::Click { x: 640, y: 400, button: 1 }).await?;
    capsule.input(Input::Text { text: "hello".into() }).await?;
    capsule.input(Input::Key { key: "Return".into() }).await?;

    capsule.navigate("https://example.org").await?;

    capsule.close().await?;
    Ok(())
}
```

## 方法

| 方法 | 说明 |
|---|---|
| `create()` | 启动容器、连接 CDP，初始页面为 `about:blank` |
| `navigate(url)` | 导航并等待 `document.readyState == complete` |
| `screenshot()` | 当前 viewport 的 PNG `Vec<u8>` |
| `input(Input)` | 鼠标/键盘事件 |
| `close()` | 停止并删除容器 |

BrowserCapsule **不提供** `exec`、`upload`、`download`：浏览器胶囊只通过 CDP 做 UI 操作。需要在隔离环境里跑命令或传文件时，使用 [`linux-capsule`](../linux-capsule/)。

输入统一走 `Input`：

| `Input` | 说明 |
|---|---|
| `Move { x, y }` | 移动鼠标 |
| `Click { x, y, button }` | 点击，1=左键、2=中键、3=右键 |
| `Scroll { x, y, delta }` | 滚轮，正数向下 |
| `Key { key }` | 按键，如 `Return`、`Tab`、`Left`、`F5` |
| `Text { text }` | 输入文本 |

坐标是 viewport 坐标，与截图尺寸一致（固定 1280×800，`deviceScaleFactor=1`）。

## 固定默认值

| 项 | 固定值 |
|---|---|
| 镜像 | `localhost/browser-capsule:1` |
| 网络 | Podman 默认 rootless 网络（slirp4netns） |
| Viewport | 1280×800 |
| CDP 端口 | 宿主 `127.0.0.1:<随机端口>` → 容器 `9223`（socat 转发到 Chromium 的 `127.0.0.1:9222`） |
| 宿主挂载 | 无 |
| 容器资源 | 2048 MB 内存 / 2 CPU / 512 pids |

最小 API 不暴露 viewport、资源、启动参数等配置；镜像可以通过
`BrowserCapsule::create_with_image(tag)` 指定（`install.sh --image` / `IMAGE=` 构建的就是这个 tag），
`create()` 使用默认标签 `localhost/browser-capsule:1`。

## 限制

- Chromium 在容器内使用 `--no-sandbox`；隔离边界是 Podman 容器，不是 Chrome sandbox。
- CDP 没有鉴权，只绑定 `127.0.0.1` 的随机端口；同一宿主上的本地进程可以控制它，不要暴露到网络。
- 截图只支持 PNG。
- `navigate` 等待 `readyState == complete`；单页应用可能在之后继续异步渲染，需要调用方自行等待或用截图轮询。
- 不提供 shell 和文件传输；这是浏览器胶囊的边界，不是遗漏。
- 默认设置 2048 MB 内存、2 CPU、512 pids；rootless 下要求 systemd 已委派 cpu/memory/pids 控制器。
- 容器共享宿主内核，不是绝对安全边界。

## 测试应用：打开百度并截图

先完成安装和镜像构建（见上文），然后：

```bash
cargo run --example baidu -- /tmp/baidu.png
```

它会：

1. 创建浏览器容器；
2. 打开 `https://www.baidu.com`；
3. 等待 2 秒让页面完成异步渲染；
4. 截图并保存到 `/tmp/baidu.png`（与其他 demo 一样用 `create_new` 写入：路径已存在时
   示例会报错而不是覆盖，换一个文件名即可；`/tmp` 是所有用户共享的，固定路径可能被别的
   账户预先创建）；
5. 关闭并删除容器。

如果还没有运行 `./install.sh` 或没有 Podman/镜像，`create()` 会返回 `Unavailable`。
