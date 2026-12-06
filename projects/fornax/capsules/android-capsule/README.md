# android-capsule

一个独立的 Rust 项目：**`AndroidCapsule::create()`** 在 rootless Podman 容器里启动 Android Emulator，并返回一个可直接操作的 handle。

宿主通过 `adb` 截图、点击/滑动、输入文本、安装 APK、启动应用。

```
宿主
  └─ android_capsule::AndroidCapsule
       └─ adb（127.0.0.1:<随机端口>）
            ▼
          Podman 容器（rootless）
            └─ Android Emulator（/dev/kvm）
```

容器共享宿主内核，不是硬安全边界；对抗性代码请用 microVM。

## 前提

- Linux 宿主机，`/dev/kvm` 可读可写；
- rootless Podman；
- 宿主机安装 `adb`；
- 约 5 GB 磁盘给 Android SDK、系统镜像和容器存储；
- 首次启动需要 1–3 分钟（软件 GPU + 完整 Android 启动）。

不需要 privileged 容器，也不需要 `binder_linux`；模拟器使用 KVM。

## 安装

普通用户执行：

```bash
cd projects/fornax/capsules/android-capsule
./install.sh
```

它会：

1. 检查 `/dev/kvm`；
2. 安装 `podman`、`uidmap`、`adb`；
3. 配置并验证 rootless `subuid/subgid`；
4. 构建 `localhost/android-capsule:1`（Debian + Android SDK + Emulator + system image）；
5. 启动临时容器，等待 Android 启动完成并做一次 `screencap`。

如果 Docker Hub 不可达：

```bash
BASE_IMAGE=docker.m.daocloud.io/library/debian:bookworm-slim \
DEBIAN_MIRROR=mirrors.tuna.tsinghua.edu.cn \
./install.sh
```

Android SDK 和系统镜像从 `dl.google.com` 下载；如果访问困难，需要给宿主机或 Podman build 配代理。

## 验证

```bash
cargo run --bin androidcapsule -- demo
```

demo 会：

- 创建 Android Emulator；
- 保存一张截图（`--out-dir` 指定目录，默认系统临时目录；文件名带进程号与时间后缀，不会覆盖已有文件，也不会跟随预先存在的符号链接）；
- 启动 `com.android.settings`；
- 再保存一张截图（同上）；
- 关闭并删除容器。

**运行证据的范围**：demo 与 `install.sh` 的冒烟测试覆盖的是 create → screenshot → launch →
screenshot → close。`input(Tap/Swipe/Text/Key)` 与 `install_apk` 在主分支上**只有代码、没有
可复现的运行记录**：demo 没有调用它们，`scripts/check-all.sh` 对 android-capsule 只跑
`cargo fmt/clippy/test/deny`（不构建镜像、不启动 podman），`src/adb.rs` 的单测只覆盖
`quote_text`/`keycode` 两个纯函数，adb 命令形状（`input tap/swipe/text/key`、`-s <serial>`）与
`install_apk` 的 `Success` 判定都没有测试。要用它们之前，请自己在装有 `/dev/kvm` 的宿主上
跑一次并保留输出。

## 库用法

```rust
use android_capsule::{AndroidCapsule, Input};

#[tokio::main]
async fn main() -> android_capsule::Result<()> {
    let capsule = AndroidCapsule::create().await?;

    let png = capsule.screenshot().await?;
    std::fs::write("screen.png", &png)?;

    capsule.input(Input::Tap { x: 540, y: 1200 }).await?;
    capsule.input(Input::Swipe {
        x1: 540, y1: 1600,
        x2: 540, y2: 600,
        duration_ms: 300,
    }).await?;
    capsule.input(Input::Text { text: "hello".into() }).await?;
    capsule.input(Input::Key { key: "Back".into() }).await?;

    capsule.install_apk(std::path::Path::new("app.apk")).await?;
    capsule.launch("com.example.app").await?;

    capsule.close().await?;
    Ok(())
}
```

## 方法

| 方法 | 说明 |
|---|---|
| `create()` | 启动模拟器并等待 `sys.boot_completed == 1` |
| `screenshot()` | 当前屏幕的 PNG `Vec<u8>` |
| `input(Input)` | Tap / Swipe / Text / Key |
| `install_apk(local)` | `adb install -r` |
| `launch(package)` | 启动包的默认 launcher activity |
| `close()` | 停止模拟器并删除容器 |

输入：

| `Input` | 说明 |
|---|---|
| `Tap { x, y }` | 点击屏幕坐标 |
| `Swipe { x1, y1, x2, y2, duration_ms }` | 滑动 |
| `Text { text }` | 输入单行文本，空格会转成 `%s` |
| `Key { key }` | `Home`、`Back`、`Return`、`Tab`、`ArrowUp` 等 |

坐标与截图尺寸一致（AVD 名为 `capsule`，设备型号 `pixel`，默认 1080×2340）。

## 固定默认值

下表是**默认值**，不是不变式：构建期可改的项在「来源」一列写明，运行期由库决定的项标 `-`。

| 项 | 默认值 | 来源 |
|---|---|---|
| 镜像 | `localhost/android-capsule:1` | `install.sh --image` / `IMAGE=`；`create_with_image(tag)` 用同一个 tag |
| Android API | 34 | 构建期 `ANDROID_API=`（经 build-arg 传给 `Containerfile`） |
| System image | `system-images;android-34;google_apis;x86_64` | 构建期 `ANDROID_IMAGE=`（同上） |
| AVD | `capsule`（`avdmanager create avd -n capsule -d pixel`） | 构建期；`entrypoint.sh` 可用 `ANDROID_AVD` 覆盖 |
| Emulator 内存 | 2048 MB | `Containerfile` 写进 AVD 的 `config.ini`（唯一来源） |
| ADB 端口 | 宿主 `127.0.0.1:<随机端口>` → 容器 `5555` | `-`（运行期由库 `free_port()` 探测，`podman start` 才真正 bind；冲突时最多重试 `PORT_ATTEMPTS` = 3 次） |
| 网络 | Podman 默认 rootless 网络 | `-` |
| 容器资源 | 4096 MB 内存 / 2 CPU / 1024 pids | `-`（运行期由库决定：`src/lib.rs` 的 `build_create_args`） |

也就是说 `ANDROID_API=35 ANDROID_IMAGE='system-images;android-35;google_apis;x86_64' ./install.sh`
会构建一个 AVD 跑 API 35 的镜像，与本表的默认值不同——按 API 版本排障时先确认构建时用的是哪个值
（`install.sh` 会把非默认的输入打进日志）。

库侧**唯一的旋钮是镜像 tag**：`create()` 用默认的 `localhost/android-capsule:1`，
`create_with_image(tag)` 用调用方给的 tag（`install.sh --image` / `IMAGE=` 构建的就是它）。

上表里的 `ANDROID_AVD` 是**镜像契约**，不是库 API：它由容器内 `entrypoint.sh` 读取（`images/android-capsule/entrypoint.sh`），
只有绕过库、直接 `podman run -e ANDROID_AVD=... 镜像` 时才生效；库的 `create` 参数里没有 `-e`
（`build_create_args`），所以从 rustdoc 里找不到它。AVD 名、分辨率、资源等其余配置同理不作为库 API 暴露。

## 限制

- 需要 `/dev/kvm`；没有 KVM 时只能软件模拟，速度不可接受。
- 使用 x86_64 system image；带 ARM native 库的 APK 不能直接运行。
- 软件 GPU（`swiftshader_indirect`），3D/视频性能有限。
- 首次启动和冷启动较慢，通常 1–3 分钟。
- 不提供 shell、`exec`、上传/下载；唯一的文件入口是 `install_apk`。
- ADB 没有鉴权，只绑定 `127.0.0.1` 的随机端口。
- 默认设置 4096 MB 内存、2 CPU、1024 pids；rootless 下要求 systemd 已委派 cpu/memory/pids 控制器。
- 容器共享宿主内核，不是绝对安全边界。
