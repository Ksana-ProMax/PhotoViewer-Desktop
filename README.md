# Photo Viewer

简易桌面图片查看器：Rust + [egui/eframe](https://github.com/emilk/egui) + wgpu（DX12），
单文件 exe，无安装、无网络依赖，OCR 全在本机跑。

## 功能

- 打开方式：双击图片走 Windows 默认程序，或把图片拖进窗口
- 同目录前后切换（自然排序，`img2` 排在 `img10` 前），左右方向键或点击两侧
- 缩放：滚轮缩放、`Ctrl` + 滚轮调步进、1:1、适应视口、缩放锚点跟随光标
- 图片编辑：亮度/对比度/饱和度等，可覆盖原图或另存副本
- 本地 OCR：PaddleOCR PP-OCRv5 导出的 ONNX，CPU 推理，检测走 DirectML 加速
- 注释：矩形 / 箭头 / 画笔，保存时直接写回原图
- 视频播放：走系统自带的 Windows Media Foundation 解码器

## 环境要求

- Windows 10 / 11 x64
- Rust 2024 edition（构建用）
- `models/` 目录（OCR 模型，**不入库**，需自行准备）：
  `det.onnx`、`rec.onnx`、`dict.txt`，来自 PaddleOCR 官方 PP-OCRv5 导出。
  缺少时 OCR 会提示“缺少模型文件”，其余功能照常可用。

## 构建与运行

```powershell
cargo build --release          # 产物：target\release\photo-viewer.exe
cargo test                     # 单元测试 + OCR 端到端测试

target\release\photo-viewer.exe              # 打开空窗口
target\release\photo-viewer.exe <图片路径>    # 直接打开某张图
```

## 打包

```powershell
cargo build --release
powershell -ExecutionPolicy Bypass -File tools\package.ps1
```

产物 `photo-viewer-win64-MMDD.zip`，内容：

```
photo-viewer.exe
DirectML.dll          OCR 检测加速用
msvcp140.dll 等       VC 运行库，目标机无需预装
models/               OCR 模型
使用说明.md
```

`tools/` 整个目录不入库（见 `.gitignore`），打包产物 `photo-viewer-win64.zip` 同样不入库。

## 渲染后端

程序默认使用 **D3D12**。

egui/eframe 底层是 wgpu，而 wgpu 默认会**同时初始化 DX12、Vulkan、GLES 三个后端**，
等于把三套显卡驱动全部拉进进程（实测多加载约 85MB 驱动代码），冷启动时要多花几百毫秒。
`src/main.rs` 的 `wgpu_options()` 把后端锁定为 DX12，其余按需用环境变量切换：

| 环境变量 | 取值 | 说明 |
| --- | --- | --- |
| `WGPU_BACKEND` | `dx12`（默认） | D3D12，Windows 原生路径，驱动最稳 |
| | `vulkan` | Vulkan |
| `WGPU_POWER_PREF` | `low` | 优先核显 |
| | `high` | 优先独显 |

```powershell
# 临时切到 Vulkan + 核显（当前会话有效）
$env:WGPU_BACKEND = 'vulkan'
$env:WGPU_POWER_PREF = 'low'
& 'target\release\photo-viewer.exe'
```

```cmd
:: cmd
set WGPU_BACKEND=vulkan & set WGPU_POWER_PREF=low
photo-viewer.exe
```

本机实测（i9 + RTX 5080 Laptop + 核显），「双击到图片显示出来」的平均耗时：

| 配置 | 平均耗时 | 进程里加载的驱动 |
| --- | --- | --- |
| 旧版：DX12 + Vulkan + GLES 全开 | ~920 ms | nvoglv64 + nvrtum64 + nvwgf2umx + nvgpucomp64（约 285MB） |
| **DX12（当前默认）** | **664 ms** | nvgpucomp64 + nvwgf2umx（约 199MB） |
| DX12 + 独显 | 575 ms | 同上 |
| DX12 + 核显 | 810 ms | 同上（**并没有真的切到 Intel**） |
| Vulkan + 独显 | 695 ms | 额外加载 nvrtum64 + nvoglv64 |
| Vulkan + 核显 | 438 ms | nvoglv64 + nvrtum64 + igdml64（Intel Vulkan） |

两个坑：

- Windows 的「图形首选项」（注册表 `UserGpuPreferences` 的 `GpuPreference=1`）**对 wgpu 的
  DX12 无效**，实测适配器仍是独显。换显卡请用 `WGPU_POWER_PREF`。
- Vulkan 跑核显虽然 warm 快一半，但仍会加载 NVIDIA 的 Vulkan 运行时和 OpenGL ICD
  （约 195MB），**冷启动未必占优**；且 Intel Vulkan 驱动在远程桌面 / 虚拟显示器环境下
  不如 DX12 稳。默认留在 DX12，按需再用环境变量试。

## 启动性能

release 版启动时间线（实测，本机 warm）：

```
   0 ms   进程创建
  47 ms   窗口句柄出现（此时画面还是空的，首帧还没画）
         ┐
         │ eframe 初始化：wgpu 实例 + DX12 设备 + 着色器编译
         │ 首帧画出来，画面才有内容
 660 ms   ┘
 664 ms   图片解码完成 → 纹理上屏
```

窗口句柄 47ms 就有了，但第一帧要等 GPU 设备就绪才画得出来，所以那段时间里
用户看到的是一个空窗口。

为此做的三处改动（都在 `src/main.rs` / `src/viewer/core.rs` / `src/loader.rs`）：

1. **首图解码提前到窗口初始化之前**：`main()` 在 `eframe::run_native` 之前就把首图
   交给后台线程，读盘与驱动初始化并行，冷启动时省下一整段等待。
2. **首图不再等目录扫描**：`current_path` 让「当前显示内容」与目录列表解耦，
   2796 个文件的枚举在后台并行完成。
3. **跳过同尺寸缩放**：目标尺寸与原图一致时直接拷贝，不再做一遍 CatmullRom 重采样。
   邻图预取也延后到首图读完磁盘之后，不跟首图抢 I/O。

测量脚本（`tools/measure_startup.ps1`，与 `package.ps1` 同目录，不入库）：

```powershell
powershell -ExecutionPolicy Bypass -File tools\measure_startup.ps1
powershell -ExecutionPolicy Bypass -File tools\measure_startup.ps1 -Exe <exe路径> -Runs 3
```

休眠或关机后醒来先跑一次，才是真实的冷启动数据。

## 目录结构

```
src/
  main.rs          入口：图标、窗口选项、首图预热、渲染后端选择
  perf.rs          性能打点宏（release 版本编译期剔除）
  console.rs       GUI 模式下把 stderr 重定向到日志文件
  settings.rs      持久化设置
  gallery.rs       同目录图片枚举与自然排序
  loader.rs        后台解码、缩放、相邻图片预取、LRU 缓存
  editor.rs        编辑参数与预览渲染
  colormix.rs      颜色调整
  annotation.rs    注释模型与绘制
  ocr.rs           ONNX 推理流水线（检测 → DB 后处理 → 裁剪 → CTC 识别）
  ocr_worker.rs    OCR 后台工作线程
  ocr_cache.rs     OCR 结果缓存
  video.rs / video/mf.rs   视频播放与 Media Foundation 封装
  icons.rs         内嵌图标
  geometry.rs      几何与坐标映射
  viewer.rs        应用状态与帧循环
  viewer/          canvas 画布 / controls 控制栏 / core 数据流 / panels 浮窗 / widgets 样式
  viewer/tests.rs  界面逻辑自动化测试
```

## 日志

GUI 子系统没有控制台，`stderr` 会被重定向到：

```
%LOCALAPPDATA%\photo-viewer\photo-viewer.log
```

超过 4MB 后下次启动自动清空。
