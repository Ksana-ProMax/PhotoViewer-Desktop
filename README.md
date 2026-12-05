# Photo Viewer

简易桌面图片查看器：Rust + [egui/eframe](https://github.com/emilk/egui) + wgpu（DX12），
单文件 exe，无安装、无网络依赖，OCR 全在本机跑。

## 功能

- 打开方式：双击图片走 Windows 默认程序，或把图片拖进窗口
- 同目录前后切换（自然排序，`img2` 排在 `img10` 前），左右方向键或点击两侧
- 缩放：滚轮缩放、`Ctrl` + 滚轮调步进、1:1、适应视口、缩放锚点跟随光标
- 图片编辑：亮度/对比度/饱和度等，可覆盖原图或另存副本
- 本地 OCR：PaddleOCR PP-OCRv5 导出的 ONNX，CPU 推理，检测走 DirectML 加速
- 注释：矩形 / 椭圆形 / 直线 / 箭头，支持线条色、填充色与透明度，可写回原图或另存副本
- 视频播放：走系统自带的 Windows Media Foundation 解码器
- 相机 RAW：索尼 ARW 等原始格式直接显影打开；RAW 不能重新编码，编辑与注释结果另存为 PNG，原文件不动

### RAW 的保存限制

RAW 无法重新编码，因此打开 RAW 时各面板里「写回原图」的按钮一律置灰不可点：

- 编辑图片窗口的「保存到原图」
- 颜色调整窗口的「保存编辑」
- 注释窗口的「保存到原图」

改用各面板的副本按钮保存，产物写到同目录（RAW 一律为 PNG，普通图片保留原格式）：

| 入口 | 产物 |
| --- | --- |
| 编辑图片 → 保存为副本 | `xxx_edited.<原格式>`，RAW 为 `xxx_edited.png` |
| 颜色调整 → 另存为编辑 | `xxx_edited.<原格式>`，RAW 为 `xxx_edited.png` |
| 注释 → 保存为副本 | `xxx_annotated.<原格式>`，RAW 为 `xxx_annotated.png` |

## 环境要求

- Windows 10 / 11 x64
- Rust 2024 edition（构建用）
- `models/` 目录（**不入库**，需自行准备），按模型分子目录：
  - `paddleocr/`：OCR 模型 `det.onnx`、`rec.onnx`、`dict.txt`，来自 PaddleOCR 官方 PP-OCRv5 导出。
  - `LFM2.5-VL/`：AI 对话模型 `LFM2.5-VL-450M-Q4_K_M.gguf`、`mmproj-LFM2.5-VL-450m-F16.gguf` 与解码参数 `vlm_manifest.json`。
  - `siglip2-large-patch16-384/`：向量模型 `vision_fp16.onnx`、`text_fp16.onnx`、`tokenizer.json`、`manifest.json`；同目录可并存转换用的 safetensors 源模型，release 暂存与打包都只取运行时文件。
  - 缺少某个子目录时对应功能不可用，其余功能照常可用。

## 注释

底栏的注释按钮打开注释窗口，形状用图标表示（矩形、椭圆形、直线、箭头）：

| 项目 | 说明 |
| --- | --- |
| 绘制形状 | 四个形状图标，点一下进入该形状的绘制模式，画完一条即退出 |
| 线条颜色 | 蓝、红、绿、黄、黑、紫六色，决定描边与箭头颜色 |
| 填充色 | 同样的六色，决定矩形 / 椭圆内部的填充色；空心圆表示不填充 |
| 线条粗细 | 占图片短边的百分比（0.1~10%） |
| 透明度 | 整条注释的不透明度（0~100%，默认 100%） |

直线与箭头没有内部区域，选中它们时**填充色整行自动失效且不可设置**；
落笔时这两类形状也会自动丢弃填充色。

底部三个按钮：

- **清空**：丢掉当前图片的全部注释。
- **保存到原图**：把注释画进原图并覆盖写盘。
- **保存为副本**：把注释画进同目录的 `xxx_annotated.png`，**原图与注释列表都不动**。

有未保存的注释时切换图片会弹出确认框，确认后注释才被丢弃。

## 构建与运行

```powershell
cargo build --release          # 产物：target\release\photo-viewer.exe
cargo test                     # 单元测试 + OCR 端到端测试
cargo test -- --test-threads=1   # 串行跑（ONNX 推理类测试建议用这个）

target\release\photo-viewer.exe              # 打开空窗口
target\release\photo-viewer.exe <图片路径>    # 直接打开某张图
```

release 构建时 `build.rs` 会把 `models/` 里的运行时模型暂存到 `target\release\models\`
（按模型分子目录，只含运行时文件，优先硬链接），所以 release 产物自带模型；
debug 与测试仍从仓库根的 `models/` 解析。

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
models/               模型，按模型分子目录：paddleocr/、LFM2.5-VL/、siglip2-large-patch16-384/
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
  ort_env.rs       进程级共享的 ONNX Runtime 环境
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
