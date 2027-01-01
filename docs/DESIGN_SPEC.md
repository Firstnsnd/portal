# Portal 设计规范 v1.0

本文档是 Portal 应用的设计规范，约束视觉风格、色彩、组件尺寸与状态管理。所有 UI 代码必须遵守；偏离即视为违规。

---

## 1. 核心设计原则

| 原则             | 说明                                                                                                                              |
|----------------|---------------------------------------------------------------------------------------------------------------------------------|
| **类型层分离**      | 用 `SessionKind` enum 在编译期区分 `Local`（无连接概念）与 `Ssh`（有连接状态机）。Local **永不**调用 `is_connected()`/`needs_reconnect()`/`reconnect_ssh()` |
| **单调状态**       | PTY `alive` flag 只从 true→false，绝不反向；SSH 用独立 5 态机 (`Connecting → Authenticating → Connected → Disconnected/Error`)               |
| **Pure egui**  | 不引入 React/Tauri/WASM，全 Rust native Immediate Mode GUI                                                                           |
| **语义色 tokens** | 所有颜色通过 `ThemeColors` struct 引用，禁止硬编码 RGB                                                                                        |
| **组合优于继承**     | 递归 `PaneNode` 树（`Terminal`/`Split`），`Tab = PaneNode + Vec<Session>`，`Window = Vec<Tab>`                                         |

---

## 2. 色彩规范

### 2.1 强制规则

- ❌ **禁止**在 UI 代码中写 `Color32::from_rgb(...)` 或 `Color32::from_rgba_*()` 硬编码颜色
- ❌ **禁止**使用 `Color32::WHITE`/`GRAY`/`RED`/`GREEN` 等内置常量作为显示色
- ✅ **允许** `Color32::TRANSPARENT`（透传 galley glyph / 透明背景）
- ✅ **允许** `Color32::from_black_alpha(n)`（阴影天生是黑色半透明）
- ✅ **允许** `Color32::PLACEHOLDER`（仅用于文本宽度测量，不渲染）
- ✅ **允许** 终端 ANSI 色（从 `(u8,u8,u8)` tuple 转换，非固定值）
- ✅ **允许** 从 `theme.{field}` 派生 alpha（如 `from_rgba_unmultiplied(theme.accent.r(), ..., 60)`）

### 2.2 ThemeColors 字段语义

23 个字段（旧 `hover_shadow`/`card_bg`/`card_hover`/`button_bg`/`success_dim`/`broadcast_bg` 已删除——阴影只走 `DIALOG_SHADOW`，悬停只走 `hover_bg`，洗色统一由 `accent` 派生）：

| 字段                                      | 语义                                    |
|-----------------------------------------|---------------------------------------|
| `bg_primary`                            | 终端/主背景                                |
| `bg_secondary`                          | 侧边栏/状态栏/导航条                           |
| `bg_elevated`                           | 卡片/活动 Tab/浮层/抽屉                       |
| `fg_primary`                            | 主文字色                                  |
| `fg_dim`                                | 辅助/弱化文字（标签、placeholder）               |
| `accent`                                | 品牌色（按钮、焦点环、链接）；选中行洗色 `accent_alpha(30)` |
| `green`                                 | 成功/已连接                                |
| `red`                                   | 错误/断联/进程退出                            |
| `warning`                               | 警告/注意（通知、端口占用）                        |
| `cursor_color`                          | 终端光标                                  |
| `hover_bg`                              | 列表/按钮悬停平铺底色（`row_hover`）              |
| `border`                                | 边框/抽屉 seam                            |
| `divider`                               | 分割线（如 SFTP 双栏中缝）                      |
| `input_bg` / `input_border`             | 输入框                                   |
| `button_text`                           | 有色按钮上的文字（primary/danger）              |
| `badge_bg`                              | 标签/徽章                                 |
| `menu_bg`                               | 下拉菜单                                  |
| `focus_ring`                            | 焦点指示（输入框描边）                           |
| `overlay_bg`                            | 模态遮罩（`modal_overlay` 全屏变暗）            |
| `error_dim`                             | 淡色错误（背景高亮）                            |
| `search_match` / `search_match_current` | 搜索匹配（非当前/当前）                          |

### 2.3 主题预设

8 套（`ThemePreset`）：Tokyo Night（默认）、Dracula、One Dark、Solarized Dark、Nord、Solarized Light、GitHub Light、One Light。每个 preset 必须填充全部 `ThemeColors` 字段。

### 2.4 终端 ANSI 色

独立于主题系统，定义在 `crates/portal-core/src/terminal/color.rs`：16 标准色 + 216 色 cube + 24 级灰阶，默认 `DEFAULT_FG=(220,228,255)` / `DEFAULT_BG=(26,27,38)`。

---

## 3. 视觉 Token 规范

所有数值必须引用 `crates/portal-ui/src/ui/tokens.rs` 或 `crates/portal-ui/src/ui/widgets.rs` 中的常量，禁止裸字面量。

### 3.1 间距

```rust
// tokens.rs
SPACE_XS = 4.0; SPACE_SM = 8.0; SPACE_MD = 12.0;
SPACE_LG = 16.0; SPACE_XL = 24.0; SPACE_2XL = 32.0;
// 弹窗标题行→正文间距，刻意不在 SPACE_* 尺度上（历史习语 10.0）
DIALOG_TITLE_GAP = 10.0;
```

### 3.2 字号

```rust
// tokens.rs
FONT_XS = 10.0; FONT_SM = 11.0; FONT_MD = 12.0; FONT_BASE = 13.0;
// tokens.rs — 一切弹窗的标题行（widgets::dialog_title 内置）
DIALOG_TITLE_SIZE = 15.0;
// widgets.rs
FONT_SIZE_LABEL = 12.0; FONT_SIZE_INPUT = 12.0; FONT_SIZE_TITLE = 14.0;
// FONT_SIZE_TITLE 仅限 hosts 抽屉表单的区块标题（14.0 strong），
// 勿与弹窗标题（DIALOG_TITLE_SIZE 15.0）混用。
```

### 3.3 圆角

```rust
// tokens.rs
RADIUS_SM = 4.0;      // rounded-sm：代码块、错误标注、SFTP 拖放底纹等高亮 wash
RADIUS_CONTROL = 6.0; // rounded-md：一切控件——按钮、输入框、选择器、chip
RADIUS_SURFACE = 8.0; // rounded-lg：一切表面——对话框、菜单、toast、聊天气泡、分段容器
```

| 场景                          | 值       | 来源                                    |
|-----------------------------|---------|---------------------------------------|
| 按钮/输入框/选择器/chip             | 6.0     | `RADIUS_CONTROL`（`INPUT_ROUNDING` 同值） |
| 对话框/菜单/toast/气泡/分段容器        | 8.0     | `RADIUS_SURFACE`（`dialog_frame`）      |
| 徽章（keychain 两枚、SFTP 拖放小徽章）  | 半高全圆 pill | `widgets::pill_rounding(rect)`        |
| 代码块/错误标注/拖放 wash            | 4.0     | `RADIUS_SM`（仅高亮 wash 保留）              |
| 全局 widget                   | 6.0     | `apply_visuals()` 统一设置                |

`DIALOG_ROUNDING` 已退役；聊天气泡是唯一混合值（`8/8/8/2`，右下 2px 是聊天尾巴）。

### 3.4 组件尺寸

| 组件       | 值                            | Token                              |
|----------|------------------------------|------------------------------------|
| 状态栏高     | 28.0                         | `STATUS_BAR_HEIGHT`                |
| Drawer 宽 | 380.0                        | `widgets::DRAWER_WIDTH`（唯一来源）      |
| Drawer 头部高 | 56.0                         | `widgets::DRAWER_HEADER_H`（`drawer_header` 内置） |
| Drawer 标题字号 | 16.0 strong                  | `widgets::DRAWER_TITLE_SIZE`         |
| Drawer 底部按钮区高 | `DRAWER_FOOTER_H`（ScrollArea 必须预留） | `widgets`                    |
| 列表行高     | 52.0                         | `LIST_ROW_HEIGHT`                  |
| 输入框高     | 20.0                         | `INPUT_HEIGHT`                     |
| 对话框宽 SM  | 300.0                        | `DIALOG_WIDTH_SM`（SFTP 表单弹窗）       |
| 对话框宽 MD  | 340.0                        | `DIALOG_WIDTH_MD`（确认删除弹窗，builder 内置） |
| 按钮最小     | 80×32                        | `widgets` primary/secondary/danger |
| 搜索栏      | 280×~32                      | `render.rs`                        |
| 导航栏宽     | `screen×0.14 clamp(150,200)` | `nav_panel.rs`                     |

### 3.5 阴影与表面分界

- 对话框/右键菜单/下拉共用 `widgets::DIALOG_SHADOW = offset(0,4) blur 12 spread 0 black@40`（`dialog_frame`、SFTP 右键菜单 Frame）。shadcn 式轻阴影，比旧的重投影收敛一档。
- **侧栏抽屉/面板完全无阴影**：`widgets::flat_drawer_frame(fill)`（直角、零边距、无边框）+ `widgets::drawer_seam(ui, theme)`（`ui.max_rect()` 左缘 1px `theme.border` 分界线）。适用：AI 抽屉、添加主机、snippet、keychain、metrics 工具抽屉。填充一律 `theme.bg_elevated`。
- **抽屉头部统一走 `widgets::drawer_header`**（56px 带、标题 16pt strong、右侧 X 关闭 + 可选 trailing 图标）。唯一例外是 AI 抽屉的自定义头部（承载模型选择器等功能控件）。
- **抽屉宽度**：表单/工具抽屉固定 `DRAWER_WIDTH`；AI 抽屉默认 `DRAWER_WIDTH` 且**用户可拖拽调宽**（280 至 screen−MIN_TERMINAL_PX），保底终端可见。
- SFTP 双栏分割线为 1px `theme.divider`（非阴影）。
- toast 阴影不变。

### 3.6 模态遮罩（modal overlay）

一切模态对话框打开时必须先调用 `widgets::modal_overlay(ctx, id, theme)`（id 用 `egui::Id::new("modal_overlay").with(站点名)`），当前 21 站点：AI run_confirm/agent_approval、hosts/snippets/keychain/settings(AI 记忆) 删除、SFTP ×5、cwd 权限 + 更新 ×5 + ZMODEM、owner_gate、SSH 2FA。

**弹窗标题行与删除确认弹窗一律走共享 widgets**（禁止手搓）：

- **删除确认弹窗一律 `widgets::confirm_dialog(ctx, theme, ConfirmDialog{..}) -> Option<ConfirmOutcome>`**：遮罩、显式站点 id、居中锚点、`DIALOG_WIDTH_MD` 宽、标题行（TriangleAlert/DIALOG/red）、右对齐 danger+secondary 页脚全部内建；无变体参数，五站（hosts/snippets/keychain/settings/SFTP 删除）逐字节同构。`Cancelled` = 取消按钮（无标题栏即无 X，builder 也不接 Esc——遮罩不挡键盘，全局 Esc 会与下层终端争抢）。
- **弹窗标题行一律 `widgets::dialog_title(ui, theme, icon, color, text)`**：DIALOG 图标 + `SPACE_XS` + `DIALOG_TITLE_SIZE` strong `fg_primary` + `DIALOG_TITLE_GAP`。唯一例外是 update_available（无图标行，仅直接引用 `DIALOG_TITLE_SIZE`）。

实现要点（**禁止"简化"**）：

- Area 层级必须是 `Order::PanelResizeLine`——egui 唯一"面板之上、任何对话框之下"的层。`Middle` 会因 `Area::begin` 的 `move_to_top` 在点击后永久盖住对话框（死锁）；`Foreground` 会挡住默认 Middle 的对话框。
- `fade_in(false)`：headless 下 Area 淡入停在 opacity 0（`Painter::add` 对 `opacity_factor == 0` 直接发 Noop），且模态出现本应即时变暗。
- 内部 `allocate_rect(screen, Sense::click())` 的响应**被有意忽略**：绝不点击遮罩关闭、绝不误触 Apply（安全方向）。
- 遮罩只挡指针不挡键盘（hit_test 只保留最高层 widget 的指针交互）——既有行为，保持不变。
- 例外（不加遮罩）：AI 全量 diff 面板（审批模态打开时须保持可用）、AI 技能浏览器（同壳的非模态接管面，库列表即其左栏）、右键菜单、composer 的 `/` 技能补全弹层（`Foreground` Area 弹层，同右键菜单一类）、toast、拖放 ghost、各抽屉（非模态）。

### 3.7 列表行悬停/选中

- **悬停 = 平铺 `hover_bg`**（`widgets::row_hover(ui, rect, hovered, theme)`），禁止 1px 底部阴影条（旧 `hover_shadow` 习语已全删）。
- **列表坐 Elevated 面上必须先铺 `bg_primary` 底字段**：OneDark 里 `hover_bg == bg_elevated`（同为 `(50,55,65)`），不铺底则悬停完全不可见。实现 = 容器内、ScrollArea 前 `painter().rect_filled(available_rect_before_wrap(), 0.0, theme.bg_primary)`；顺序承重——底字段画在 dock（footer TopBottomPanel）之后、列表之前，footer 自己坐在 Elevated 上。（现役列表都坐在 `bg_secondary`/`bg_primary` 上、`hover_bg` 可见，无此问题；但只要新列表落到 Elevated 面上，此条立即生效。）
- **选中 = `theme.accent_alpha(30)`**（app 全统一，含 AI diff 文件行）。
- **两行列表的文字档位**：行 1 = `FONT_BASE`(13) plain `fg_primary`、行 2 = `FONT_XS`(10) `fg_dim`（hosts/snippets/keychain/history/replay 五视图一致；`FONT_SM`(11) 只用于抽屉/设置页的段落级次要文本，不进列表行）。骑标题的计数/元数据 = `FONT_XS` `fg_dim` + 自然 item_spacing（抽屉头模型 id 同款），不加显式间距。
- **路径文本一律 monospace**（app 级惯例：sftp 面包屑/permissions、editor 目录标签、工具卡路径、diff 文件名）——prose 前缀可保持比例字体，路径段单独一枚 galley 用 `FontId::monospace`（先例：技能库 footer 的"前缀 + mono 路径"两段布局）；同串内截断只用一种省略号机制（中缀 `shorten_path` 按像素预算动态取字数，像素截断只兜底），杜绝双省略号。
- 已是目标形态、不动的既有习语：SFTP 拖放目标 `accent_alpha(15)` wash、replay 行 armed `error_dim`/ticked `accent_alpha(15)` 填充、SFTP 列焦点条。
- 输入框焦点环：五个输入包装（`text_input`/`password_input`/`text_area`/`fixed_input`/`fixed_password_input`）在 `has_focus() || hovered()` 时画 1px `focus_ring` 描边（`INPUT_ROUNDING`）。
- **表单控件一律走 `widgets` 共享家族**（2027-01 设置页统一后确立）：按钮只用 `primary_button`/`secondary_button`/`danger_button`/`text_button`/`icon_button`，禁止手搓 `egui::Button`；输入只用 `text_input` 家族——设置页内联行用 `fixed_input`/`fixed_password_input`（字段宽统一 `SETTINGS_FIELD_W` 300，行内小字段 `SETTINGS_INLINE_W` 180）、抽屉堆叠表单用 `form_field` + `text_input`。裸 `TextEdit` 仅限特殊形态（composer、多行编辑器）。`fixed_input`/`fixed_password_input` 返回内层 `Response`，`lost_focus → *changed` 语义照旧。
- 列表行删除动作 = 行右缘 `icon_button`（Trash2，静态 `fg_dim`、悬停变红 + `row_hover` 洗底），不再用每行常驻 `danger_button`（先例：AI 记忆管理行；行内手绘互斥于预分配行几何时按 `icon_button` 同款行为 inline 实现）。

### 3.8 图标规范（Lucide + epaint 矢量）

> 本章合并了原《SSH 工具图标选型与使用规范》的全部内容（该文件已退役）。

#### 3.8.1 总体选型策略

- **主 UI 图标全部 Lucide**（目标占比 85%～90%，不为"100% 纯血"硬凑不贴切的图标）：终端、分屏、SFTP 基础操作、隧道/安全、设置与导航。已落地：47 图标一枚举（`crates/portal-ui/src/ui/icons/mod.rs` 的 `Icon`），全部来自 Lucide。
- **状态指示与主操作用小圆点色标 + 实心底衬拉开层级**，避免高密度深色界面被细线图标铺满导致视觉疲劳。已落地：`icons::status_dot`（§4 终端状态点、editor 未保存点、history 成功/失败点、hosts REC、转发状态点）。
- **系统 / 发行版 Logo**（Simple Icons / Devicon 单色 SVG，主机树区分 Ubuntu/CentOS/Windows/Docker 等）：**未实施，另立项**——需 HostEntry 持久化 OS 字段 + 探针管线；当前不引入。
- **系统托盘 / App 主图标**：单独设计，不拿 Lucide 线框充当。托盘当前不存在，**另立项**；App 图标已有 `scripts/gen-icon.py` 体系。
- **极少数终端专属符号**（如"广播到所有标签页"）：Lucide 表意不够直白时自绘同规范 SVG（24×24 网格、圆角端点）。当前 `Radio` 已覆盖广播；无自绘需求。

#### 3.8.2 视觉参数档位（IconStyle）

深色主题 + 信息密度高的 SSH 界面下固定参数，保证整套图标不发虚、不凌乱。线宽为 24 空间值，渲染按 `size/24` 缩放——与 Lucide web 语义一致（"16px、stroke 1.75" ≈ 1.17 屏幕 px）：

| 档位 | size·stroke | 用途（原规范"使用位置"） |
|---|---|---|
| NAV / TOOLBAR | 16·1.75 | 侧边栏/顶部工具栏——保持克制，不抢终端文字焦点 |
| ROW | 14·1.75 | 列表行、SFTP 文件行（原 14~15px 档） |
| INLINE | 12·2 | chip、徽章、角色标 |
| TAB | 14·2 | tab 关闭/工具/新建、toast/搜索条关闭 |
| DIALOG / DIALOG_LG | 20·1.5 / 24·1.5 | 弹窗标题（大尺寸减细描边防笨重） |
| EMPTY | 32·1.5 | 空状态提示 |
| PRIMARY | 16·2 | 新建会话/主按钮（搭配色块突出主操作，`icon_text_button`） |

原规范"文件夹半透明主题色 fill 便于扫视"落地为 `icons::paint_folder_wash`——目录行 Folder 图标背后的 accent 派生圆角 wash（§2.1 允许的派生色），不做填充几何。

#### 3.8.3 实现架构

图标库为 [Lucide](https://lucide.dev)（**lucide-static 0.544.0 pinned**——上游有改名史，必须钉版本；ISC License，生成物头部有署名）。SVG 在生成期扁平化为折线（`make icons` → `scripts/gen_lucide_icons.py` → `crates/portal-ui/src/ui/icons/lucide_data.rs`，**禁止手改**），运行时 `crates/portal-ui/src/ui/icons/` 是纯解释器：24 单位空间等比缩放 + `PathShape` 描边 + 预计算关节圆点补圆头 cap/join（epaint `Stroke` 无 cap/join 字段，butt cap + miter join 用圆盘模拟）。**零新依赖**——不用图标字体（epaint Stroke 无法变线宽）、不用纹理缓存（主题/hover 换色会击穿缓存）。**按需打包**天然成立：二进制里只有 `Icon` 枚举列出的图标；新增一枚 = vendored SVG + 枚举变体 + `make icons`。

#### 3.8.4 核心模块映射

原规范模块映射的落地版（与 `Icon` 枚举分组一一对应）：

| 模块 | 落地图标 |
|---|---|
| 连接与会话 | `Server`（SSH 导航）、`Terminal`（终端导航）、`HardDrive`（本地机器行，区别于 nav Terminal 语义）、`Unplug`（断开连接） |
| 标签与分屏 | `Plus`、`X`、`Ellipsis`、`Radio`（广播）、`ArrowLeft`（SFTP 后退） |
| SFTP 与文件 | `entry_icon` 分类：`Folder`/`FolderOpen`/`FolderPlus`/`FolderTree`、`File`/`FileText`/`FileCode`/`FileArchive`/`FileKey`/`FilePlus`、`Link2`（符号链接）、`Upload`、`ArrowDownUp`（换侧）、`Eye`/`EyeOff`、`RefreshCw`、`Pencil` |
| 隧道与安全 | `KeyRound`（keychain）、`Lock`（保护主机）、`Waypoints`（转发链徽章） |
| 快捷操作 | `Zap`（snippets）、`Play`（replay）、`History`（历史）、`Settings` |
| AI | `Sparkles`（角色标/空状态/orb）、`Info`/`TriangleAlert`/`CircleX`（toast 级别） |

原规范点名的 `network`/`globe`/`plug`/`cable`/`columns-2`/`rows-2`/`pin`/`shield`/`route`/`send`/`star`/`download` 未入选（YAGNI：无调用点）；需要时走同一管线新增。

#### 3.8.5 强制规则（工程避坑）

- **统一封装一层**：站点禁止覆写 size/stroke——嫌细改 `IconStyle` 档位一行（中央包装层的意义）；rect 像素对齐防糊。
- **图标颜色一律不透明 `ThemeColors` 色，禁止 `*_alpha` 画图标**——cap/join 圆盘与描边象限重叠，半透明色会显 alpha 缝。
- **状态指示保持圆点**（`icons::status_dot`），不做线性图标。
- **文件行图标**走 `icons::entry_icon(name, is_dir, is_symlink)`，禁止按站点手写字形映射。
- **文本宽度预算参与者不换图标**：SFTP 面包屑 `…`、toast 内联文本、crosshair 合并串 `↓x ↑y`。
- **白名单字形**：replay 选择模式的 ✓ 是复选框不是图标；`⌘`/`⇧` 等快捷键记法与 i18n 内容（`↑`/`→`）是文本；AI markdown LaTeX 不动。
- **可点图标**用 `widgets::icon_button`（分配 ≥16px 点击目标 + hover wash）；图标+文字用 `widgets::icon_text_button`。
- **托盘/App 图标**不在本章范围（见 3.8.1）。

---

## 4. 终端渲染规范

| 属性             | 值                                                       |
|----------------|---------------------------------------------------------|
| `pad_x`        | 8.0px                                                   |
| `pad_y_top`    | 6.0px                                                   |
| `pad_y_bottom` | 0.0px                                                   |
| 字符宽度           | `"MM".width / 2`（galley composition 测量，非 `glyph_width`） |
| 行高             | `fonts.row_height(font_id).ceil()`                      |
| 光标（活跃）         | 2px 竖线，`cursor_color`，500ms 闪烁                          |
| 光标（非活跃）        | 1.5px 竖线，`cursor_color` alpha 140                       |
| 选择高亮           | `accent_alpha(60)`                                      |
| Tab 内边距        | `Margin::symmetric(12, 4)`                              |
| Tab 圆角         | `Rounding::same(8)`                                     |
| Tab 间距         | 6px                                                     |
| 状态点            | `icons::status_dot` r=4.0（保持圆点）                        |
| 关闭按钮           | `widgets::icon_button(X, TAB)`                          |
| 广播指示器          | `icons::show(Radio, TAB)`                               |

---

## 5. 状态管理规范

- **Local 会话**：仅用 `has_exited()`（读 `alive` flag）
- **SSH 会话**：通过 `match SessionKind::Ssh(ssh, _, _)` 访问 `ssh.connection_state()` 等
- **`reconnect_ssh()` 调用前必须检查 `SessionKind::Ssh`**，不允许对 Local 静默 no-op
- **`unwrap()` 守卫**必须检查所依赖的不变量本身（如 `Option::is_some()`），不可依赖间接属性
- **不可达分支**用 `expect()` 显式表达，而非伪装成可恢复的 fallback

---

## 6. 合规审计方法

```bash
# 硬编码颜色违规（应为空）
grep -rn 'Color32::GRAY\|Color32::GREEN\|Color32::RED' crates/ --include='*.rs' \
  | grep -v 'crates/portal-ui/src/ui/theme.rs' | grep -v 'crates/portal-core/src/terminal/color.rs'

# UI 图标字形残留——代码命中只允许四处白名单（input.rs ↑/↓ 键名渲染、
# replay 选择模式 ✓ 复选框、metrics crosshair "↓x ↑y" 合并串），其余命中
# 应为注释；i18n 内容文本（↑/→ 等）不在审计范围
grep -rn 'u{2726}\|u{2715}\|u{2713}\|u{2039}\|u{203A}\|u{25CF}\|u{00D7}\|u{2139}\|u{274C}\|u{26A0}\|u{2193}\|u{2191}\|u{1F5}\|✦\|✕\|▲\|▼\|◉\|↕\|↻\|📂\|📁\|📄\|🔑\|🗑\|⚠' crates/portal-ui/src/ui --include='*.rs' \
  | grep -v 'crates/portal-ui/src/ui/i18n/'

# 验证
cargo build && cargo test && cargo clippy
```

- 0 compile errors，0 clippy warnings
- 全部测试通过
- 上述 grep 无违规残留
