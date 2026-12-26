# zlib-rs

Z-Library 命令行与终端界面，是 [heartleo/zlib](https://github.com/heartleo/zlib)（Go / Cobra / Bubble Tea）的 **Rust 重写版**。

它不是逐行翻译：协议层（EAPI）按 Go 版源码逐个端点核对后重新实现，应用层、命令行、终端界面按 Rust 的惯用方式重新拆分。目前**搜索、浏览、下载等核心流程已经可用**，MCP 服务器和微信读书导入也已可用；Kindle 尚未迁移，电子书元数据只做了一部分（仅 EPUB、仅 Open Library），详见 [迁移状态](#迁移状态)。

只有一个可执行文件 `zlib`，三个前端都是它的子命令：

- `zlib <命令>` —— 命令行（登录、搜索与筛选、书单、下载、资料、域名检测、镜像、设置与自更新，大多支持 `--json`）
- `zlib tui` —— 终端界面（搜索表单、书单、详情、封面、下载、资料、域名检测、主题）
- `zlib mcp` —— MCP 服务器（stdio，11 个工具：搜索、详情、书单、历史、资料、域名检测、下载、导入微信读书；详见 [MCP 服务器](#mcp-服务器)）

## 目录

- [迁移状态](#迁移状态)
- [安装](#安装)
- [快速开始](#快速开始)
- [命令行用法](#命令行用法)
- [终端界面用法](#终端界面用法)
- [MCP 服务器](#mcp-服务器)
- [配置与数据](#配置与数据)
- [从 Go 版迁移](#从-go-版迁移)
- [项目结构](#项目结构)
- [开发与发布](#开发与发布)
- [已知限制](#已知限制)

## 迁移状态

✅ 已实现　🔶 部分实现　❌ 未实现

| Go 版功能 | 命令行 `zlib` | 终端界面 `zlib tui` | 说明 |
| --- | :---: | :---: | --- |
| 邮箱密码登录 | ✅ | ✅ | 命令行不带参数时交互输入，密码不回显 |
| 浏览器 Cookie 导入登录 | ✅ | ❌ | `zlib login --cookies <文件>` |
| 搜索与筛选 | ✅ | ✅ | 年份、语言、格式、精确匹配、排序 |
| 收藏 / 推荐 / 最受欢迎 | ✅ | ✅ | |
| 下载历史 | 🔶 | ✅ | 命令行可查看；Go 版 `history --download/--delete/--format` 未迁移（删除用 `delete-history`） |
| 书籍详情 | ❌ | ✅ | |
| 下载 | ✅ | ✅ | 重试、停滞检测、拦截页识别、原子落盘 |
| 个人资料 / 每日额度 | ✅ | ✅ | |
| 域名检测（doctor） | ✅ | ✅ | |
| 切换域名、信任自己的镜像 | ✅ | ✅ | 命令行：`config domain`、`mirrors` |
| 代理 | ✅ | ✅ | 环境变量 `ZLIB_PROXY` |
| `--json` 输出 | ✅ | – | 结构与 Go 版一致 |
| 颜色主题 | – | ✅ | 20 个内置主题，实时预览 |
| 封面显示 | – | ✅ | 选中书籍卡片左侧；Kitty / iTerm2 / Sixel，不支持时退化为半块字符；`ZLIB_COVERS=off` 关闭；见 [封面](#封面) |
| 发送到 Kindle | ❌ | ❌ | `--send-to-kindle` 目前总是提示"未配置" |
| 导入微信读书 | ✅ | ❌ | `zlib weread login/logout/import/whoami` 和 `download --send-to-weread`；TUI 里没有入口 |
| 电子书元数据（查询 / 编辑） | 🔶 | ❌ | `zlib meta` 只支持 EPUB，只有 Open Library 一个来源，只能“查询后套用候选”，不能手动改字段；MOBI / PDF / FB2 / DOCX 和 Google Books / Goodreads / 豆瓣 / 微信读书来源是占位 |
| MCP 服务器 | ✅ | – | `zlib mcp`，11 个工具；没有 `send_to_kindle` / 元数据工具（对应功能还没迁移） |
| Agent 插件 / 站点 / 文档 | ❌ | – | Go 版的 `plugins/`、`packaging/mcpb`、`site/` 没有迁移 |
| 自更新（`update`） | ✅ | – | `zlib update` 从 GitHub Releases 下载当前平台文件，校验 `SHA256SUMS.txt` 后替换可执行文件；`--check` 只检查 |
| Homebrew / winget / 安装脚本 | ❌ | – | 目前只有 GitHub Release 二进制，可用 `zlib update` 升级 |

## 安装

### 下载二进制

在 [Releases](../../releases) 下载对应平台的压缩包，解压后把 `zlib` 放到 `PATH` 里。

| 平台 | 文件名中的 target |
| --- | --- |
| Linux x86_64 / arm64（静态链接 musl，不依赖 glibc） | `x86_64-unknown-linux-musl` / `aarch64-unknown-linux-musl` |
| macOS Intel / Apple Silicon | `x86_64-apple-darwin` / `aarch64-apple-darwin` |
| Windows x86_64 | `x86_64-pc-windows-msvc`（`.zip`，其余为 `.tar.gz`） |

压缩包名形如 `zlib-v0.1.0-x86_64-unknown-linux-musl.tar.gz`，里面有 `zlib` 和 `README.md`。命令行、终端界面、MCP 服务器都在这一个文件里：`zlib <命令>` / `zlib tui` / `zlib mcp`。
同一个 Release 里的 `SHA256SUMS.txt` 可用来校验。安装后也可以用 `zlib update` 直接升级到最新的 GitHub Release（见 [更新](#更新)）。

### 从源码构建

需要 **Rust 1.88 或更新**（部分依赖使用 edition 2024）。

```sh
git clone <本仓库>
cd zlib-rs

# 编译（产物是 target/release/zlib）
cargo build --release --locked -p zlib

# 或者安装到 ~/.cargo/bin
cargo install --path crates/zlib --locked
```

## 快速开始

你需要一个 Z-Library 账号。

```sh
# 1. 登录（不带参数时会询问邮箱和密码，密码不回显）
zlib login

# 2. 搜索，第一列的 id:hash 就是下载要用的编号
zlib search dune --ext epub

# 3. 下载
zlib download 1234567:abcdef1234 --dir ~/Books
```

或者直接用终端界面：

```sh
zlib tui
```

按 `/` 打开命令面板，选 `/search`，输入书名，按 `Ctrl+S` 搜索（也可以直接输入 `/search dune` 回车）；选中一本书按 `Enter`，确认后选择下载目录。

**默认域名连不上怎么办？** 先不要登录，运行 `zlib doctor` 看当前网络下哪些域名可用，再用 `zlib config domain <域名>` 切换；也可以在 `zlib tui` 里用 `/doctor`。之后再登录。

## 命令行用法

```sh
zlib --help
zlib <命令> --help
```

| 命令 | 说明 |
| --- | --- |
| `zlib login [--email ..] [--password ..] [--domain ..] [--cookies <文件>]` | 登录并保存会话 |
| `zlib logout` | 清除已保存的会话 |
| `zlib search <关键词...> [筛选] [-p 页码] [-n 每页数量] [--full-title] [--json]` | 搜索 |
| `zlib download <id:hash> [--dir <目录>]` | 下载一本书 |
| `zlib saved [-p 页码]`（别名 `favorites`） | 收藏列表 |
| `zlib recommended` | 推荐书单 |
| `zlib popular`（别名 `most-popular`） | 最受欢迎书单 |
| `zlib history [-p 页码]` | 下载历史 |
| `zlib delete-history <id>` | 从服务器的下载历史里删除一条（本地文件不动）；接受数字 id 或 `id:hash` |
| `zlib profile` | 账号信息与每日下载额度 |
| `zlib doctor` | 检查哪些域名可用 |
| `zlib update [--check]` | 从 GitHub Releases 更新到最新版本；`--check` 只检查是否可用 |
| `zlib mirrors list \| add <url> \| remove <url>` | 管理你信任的镜像 |
| `zlib config [show \| download-dir [路径] \| domain [url]]` | 查看或修改设置 |

列表类命令（`search`、`saved`、`recommended`、`popular`、`history`）都支持 `--full-title`（不截断书名）和 `--json`；`profile`、`doctor` 支持 `--json`。

### 登录

不带参数时在终端里询问：邮箱框里直接回车会使用上次登录的邮箱，密码输入不回显。

```sh
zlib login
zlib login --domain https://z-lib.gd                  # 指定域名
printf 'me@example.com\nmy-password\n' | zlib login   # 管道输入（脚本用）
zlib login --email me@example.com --password '...'    # 不推荐：密码会留在 shell 历史和 ps 里
```

提示文字写到 stderr，stdout 保持干净。

**用浏览器的登录态登录**（账号无法用密码登录时）：用浏览器扩展在已登录的 Z-Library 页面导出 Netscape 格式的 `cookies.txt`，然后

```sh
zlib login --cookies ~/Downloads/cookies.txt
zlib profile        # 验证会话是否可用
```

只会导入适用于目标域名根路径的未过期 Cookie，并要求文件里有 `remix_userid` 和 `remix_userkey`。导入不联网，所以请用 `zlib profile` 确认。

### 搜索

多个词会合并成一个查询，不需要加引号：

```sh
zlib search the three body problem
zlib search 三体 -n 20 -p 2
zlib search dune --ext epub,pdf --language english --from-year 1990 --to-year 2020 --exact --order year
```

| 筛选 | 说明 |
| --- | --- |
| `--ext`（别名 `--format`） | 文件格式：`txt pdf fb2 epub lit mobi rtf djv djvu azw azw3`；可重复或用逗号分隔 |
| `--language` | 语言：`english chinese russian french german spanish japanese korean italian portuguese arabic dutch polish turkish hindi` |
| `--from-year` / `--to-year` | 出版年份，四位数（1000–9999），起始不能晚于结束 |
| `--exact` | 精确匹配 |
| `--order` | `popular bestmatch date_created date_updated date year titleA title filesize filesizeA`，另有别名 `newest`、`recent` |

- 参数在联网**之前**校验：写错格式或年份会立刻报错并列出合法取值，不会先等一次网络。
- 每页默认 50 条（`-n` / `--count`，旧名 `--limit` 仍可用），页码 `-p` / `--page`。
- 想要交互式的搜索表单和书单浏览，请用 `zlib tui`。

### 下载

搜索结果每行第一列是书的编号，形如 `1234567:abcdef1234`（数字 id + 哈希），原样传给 `download`：

```sh
zlib download 1234567:abcdef1234
zlib download 1234567:abcdef1234 --dir ~/Books
```

保存目录的优先级：`--dir` > `ZLIB_DOWNLOAD_DIR` 环境变量 > `zlib config download-dir` 设置的默认目录 > 当前目录。

- 文件名取自服务器返回的 `Content-Disposition`，不是用书名拼出来的。
- 下载失败会自动重试（默认 3 次，可用 `ZLIB_DOWNLOAD_RETRIES` 调整），写入使用临时文件 + 原子改名，中途失败不会留下半截文件。

### 更新

`zlib update` 查询 GitHub Release（`iKeepLearn/zlib-rs`）的最新正式版本，下载当前平台的压缩包，用同一 Release 里的 `SHA256SUMS.txt` 校验 SHA-256，然后原子替换正在运行的 `zlib`（保留文件权限）。

```sh
zlib update            # 有新版本时下载、校验并替换
zlib update --check    # 只检查是否有新版本，不下载、不替换
```

- 只替换当前正在运行的可执行文件，因此该文件需要可写；如果当前构建比最新 Release 还新（例如从源码构建的开发版），不会降级。
- 替换后重启 `zlib` 生效。Windows 上正在运行的旧文件会暂存为 `zlib.exe.old`，下次更新时自动清理。
- 下载和查询沿用 `ZLIB_PROXY`，环境里的 `HTTPS_PROXY` 等标准代理变量也会被 HTTP 客户端识别。

### 域名、镜像与设置

```sh
zlib doctor                        # 只列出确认可用的域名，* 标出当前域名；没有可用域名时退出码为 1
zlib doctor --json                 # 可用域名的 JSON 数组
zlib config                        # 配置目录、当前域名、下载目录、是否已登录
zlib config domain https://z-lib.gd          # 切换域名（会先检查可用性，--force 跳过检查）
zlib config download-dir ~/Books   # 设置默认下载目录（目录必须已存在）
zlib mirrors list
zlib mirrors add https://example.org         # 检查对方真的是 Z-Library 后，询问是否信任
zlib mirrors add https://example.org --yes   # 脚本用：跳过询问
zlib mirrors remove https://example.org
```

**信任镜像意味着你的登录 Cookie 会发给它。** `mirrors add` 会先探测对方是否真的以 Z-Library 的方式应答，再要求你明确确认；没有终端又没带 `--yes` 时会拒绝。"可用"要求拿到 Z-Library 自己的应答，而不是随便一个 200。

### 微信读书与元数据

```bash
zlib weread login                      # 用微信扫码登录
zlib weread whoami                     # 看当前登录的是哪个微信读书账号
zlib weread import ~/Books/dune.epub   # 导入本地文件到书架
zlib weread logout                     # 删除保存的登录
zlib download <id:hash> --send-to-weread   # 下载后直接导入
```

可导入 EPUB、PDF、MOBI、AZW3、TXT；TXT 最大 20 MiB，其余最大 300 MiB。每次导入都计入微信读书的导入额度；如果错误提示“导入结果未确认”，先在手机上看书架，**不要直接重试**。

```bash
zlib meta book.epub                    # 只打印文件现有的元数据
zlib meta book.epub --fetch            # 在 Open Library 查找候选并列出
zlib meta book.epub --fetch --title "Dune" --authors "Frank Herbert"   # 换关键词再查
zlib meta book.epub --apply 1          # 套用第 1 个候选（会重新查一次）
```

`--apply N` 会写入候选里文件还没有的字段，把握不大的匹配（输出里标了“check edition”/“may be another book”）不会自动填。因为它是重新查找一次，两次查询之间候选顺序可能变化，套用前请确认输出里的第 N 项就是你要的那本。目前只支持 EPUB，写入会重新生成 OPF，文件里的注释和非标准扩展元素会丢失。

### JSON 输出

结构与 Go 版一致，已有的脚本和 Agent 可以原样使用。**书的 `id` 一律输出为 `id:hash`**（`download` 要的就是这个形式）：

| 命令 | 输出 |
| --- | --- |
| `search --json` | `{"books": [...], "page": 1, "total_pages": 5}` |
| `saved` / `recommended` / `popular --json` | 书的数组（没有结果时是 `[]`） |
| `history --json` | `{"items": [...], "page": 1, "total_pages": 3}` |
| `profile --json` | 账号字段，额度（`daily_amount`、`daily_allowed`、`daily_remaining`）平铺在顶层；`quota_known` 为 `false` 时 0 不代表额度用完 |
| `doctor --json` | 可用域名的数组；没有可用域名时输出 `[]` 且退出码为 1 |

JSON 是单行紧凑格式，方便 `jq` 处理；未设置的可选字段会被省略，而不是输出 `null`。

### 等待与错误

- 联网命令等待期间在 stderr 显示 spinner（响应很快时不出现；stderr 被重定向时不输出任何控制字符）。
- 失败时在 stderr 输出 `✗ Error: ...` 并以退出码 1 结束；参数错误的退出码是 2。
- 连接类错误会给出"换个域名"的提示：用 `zlib doctor` 和 `zlib config domain` 处理。
- `RUST_LOG=debug zlib ...` 可以打开详细日志。

## 终端界面用法

```sh
zlib tui
```

没有已保存的会话时直接打开登录表单；`Esc` 回到未登录首页，首页按 `Enter` 再次登录。已登录时首页列出所有命令。**每个界面的底部都会列出当前可用的按键。**

### 命令

首页按 `/` 打开命令面板（书单页用 `Ctrl+K`）。输入时过滤命令，`↑/↓` 选择，`Tab` 补全，`Enter` 执行（只输入了命令名的一部分也会执行选中的那个）；带参数时直接执行，例如 `/search dune`。

| 命令 | 说明 |
| --- | --- |
| `/search [关键词]` | 带筛选的搜索；带关键词则直接搜索 |
| `/favorites` | 收藏 |
| `/recommended` | 推荐 |
| `/most-popular` | 最受欢迎 |
| `/history` | 下载历史 |
| `/profile` | 账号信息与每日下载额度 |
| `/config` | 设置首页 |
| `/config domain` | 域名：检测、切换、添加 / 移除你信任的镜像 |
| `/config download` | 默认下载目录 |
| `/theme` | 颜色主题（上下移动实时预览，`Enter` 保存，`Esc` 取消） |
| `/doctor` | 并发检查所有已知域名，只列出可用的 |
| `/login` `/logout` `/quit` | 登录 / 退出登录 / 退出 |

需要登录的命令在未登录时不会执行：它会被记下来，登录成功后**自动继续执行**。

### 书单页（搜索结果、收藏、推荐、最受欢迎、历史）

| 按键 | 作用 |
| --- | --- |
| `↑/↓` 或 `j/k` | 选择；`PgUp/PgDn` 翻屏，`Home/End` 跳到首尾 |
| `←/→` | 上一页 / 下一页（搜索、收藏、历史；推荐和最受欢迎没有分页） |
| `i` | 书籍详情 |
| `Enter` | 下载所选书籍：确认 → 选目录 → 进度 → 完成页 |
| `Ctrl+F` | 修改当前搜索的关键词和筛选（仅搜索结果） |
| `x` | 从下载历史里删除所选（仅历史，需确认；本地文件不动） |
| `Ctrl+K` | 打开命令面板 |
| `q` / `Esc` | 返回（在详情里先关闭详情） |

选中书籍的详情在停留约 140 毫秒后才加载，并按书缓存，快速滚动不会逐本发请求。

### 搜索表单

查询词、起止年份、语言（多选）、格式（多选，一个都不选表示不限）、精确匹配、排序。

`Tab` / `Shift+Tab` 切换字段；在查询框里 `Enter` 直接搜索；在语言、格式、排序上 `Enter` 打开选择器（`Space` 切换，`Ctrl+A` 全选 / 清空）；`Ctrl+S` 在任何位置提交；`Esc` 取消。校验错误（例如结束年份早于起始年份）显示在对应字段下面。年份规则与命令行相同（四位数）。

### 下载

确认后进入目录选择：

- **Download here** 使用显示的目录（初始为默认下载目录，没有则为当前目录）。
- **Choose another folder** 打开文件夹浏览器：`Enter` 进入、`←` 回上级、`Space` 选定当前文件夹、`/` 或 `e` 手输路径。
- 这里选的目录**只用于这一次下载**，不会改默认值；要改默认值用 `/config download`。

下载中 `Esc` 取消；完成页显示完整保存路径，按 `Enter` 返回；失败页按 `r` 重试（沿用同一本书和同一目录）。错误信息里的签名下载链接一律隐藏。

### 连接失败

任何页面遇到连接类错误（超时、DNS、握手失败、被 DiamWall 拦截、重定向循环、下载停滞）时，用同样的话术和按键：

| 按键 | 作用 |
| --- | --- |
| `r` | 重试 |
| `d` | 打开域名页换一个域名，关闭后自动重新执行刚才失败的命令 |
| `Esc` | 返回 |

### 域名页与 doctor

`/doctor` 并发检查所有已知域名，只列出**确认可用**的，`●` 标出当前域名，`Enter` 切换。

`/config domain` 在同一页面里列出你信任的镜像和内置域名，检查结果陆续出现（✓ 可用 / ✗ 不可用及原因）。`Enter` 切换，`a` 添加镜像，`d` 移除镜像，`r` 重新检查。

内置域名：`1lib.sk`、`article.sk`、`articles.sk`、`z-lib.by`、`z-lib.fm`、`z-lib.gd`、`z-lib.gl`、`z-lib.sk`、`z-library.ec`、`z-library.im`、`z-library.qa`、`z-library.sk`、`z-library.website`、`zlib.bz`（及其子域名）。其它域名必须先作为镜像被你信任才能使用。

### 封面

终端窗口至少 **100 列 × 20 行**时，选中书籍的卡片左侧会显示封面（18 × 9 个字符格）；窗口更小时整块不出现，卡片文字照常占满。书籍列表和详情页都有。

启动时 `zlib tui` 会向终端查询它支持的图片协议：Kitty、iTerm2、Sixel 都能显示真正的图片；**不支持任何图片协议的终端会退化成半块字符（`▀`）**，能看出封面的大概样子但很粗糙。终端不回应查询时启动会多等 1 秒再退化。

- 光标附近各 4 本会提前加载，翻页时通常已经就绪；加载中显示转圈，这本书没有封面显示 `No cover`，取不到或解不了显示 `Unavailable`（本页内不重试）。
- 下载历史的列表项本身没有封面地址，要等该书的详情回来之后才会出现封面。
- 对话框和命令面板打开时封面不画（终端图片不会被变暗，也可能穿透对话框）。
- 封面缓存在系统缓存目录下的 `zlib/covers`（Linux 是 `~/.cache/zlib/covers`），最多 300 张或 96 MiB，超出时淘汰最久没用的。在 Unix 上目录权限为 `0700`（仅当前用户可访问）；Windows 上沿用用户缓存目录自己的权限。

**隐私和网络**：每本书的封面是一次对第三方 CDN 的 HTTPS 请求。不想要（或网络很慢）时设 `ZLIB_COVERS=off`（也接受 `0` / `false` / `no`），此时既不显示封面，也不向终端发查询、不发任何封面请求。

封面地址来自镜像站的响应，是**不可信数据**，所以封面走独立的下载通道：不带账号 Cookie；只允许 `https`、不带账号密码、不带端口、主机不能是本机或内网（含 `169.254.169.254` 这类云元数据地址和 `100.64.0.0/10`）；每一跳重定向都重新校验；没有配置代理时，连接前还会拦掉"域名解析到内网地址"的情况（DNS 重绑定）；响应最大 2 MiB，6 秒超时；图片先读头部尺寸，单边超过 4096 像素或总像素超过 400 万就拒绝，只启用 jpeg / png / webp / gif 解码器。

## MCP 服务器

`zlib mcp` 通过 stdio 提供 [MCP](https://modelcontextprotocol.io) 服务，让 Claude Code、Codex 这类 agent 搜索和下载书。它用的是 `zlib login` 保存的会话；**不要在聊天里把密码或 Cookie 交给 agent**，登录请在自己的终端里做。

### 接入

```bash
# Claude Code
claude mcp add zlib -- zlib mcp --allowed-dir ~/Books

# 其它客户端：命令填 zlib，参数填 mcp，其后按需添加
```

### 工具

| 工具 | 作用 | 需要登录 |
| --- | --- | --- |
| `search_books` | 搜索，可按格式、语言、年份、精确匹配、排序筛选（默认每页 10 条） | ✅ |
| `get_book` | 一本书的详情（ISBN、简介、页数……） | ✅ |
| `get_recommended_books` / `get_most_popular_books` | 推荐 / 最受欢迎 | ✅ |
| `get_saved_books` | 收藏 | ✅ |
| `get_download_history` | 下载历史，可按格式过滤 | ✅ |
| `get_profile` | 账号资料和每日额度 | ✅ |
| `check_domains` | 探测可用域名（不登录、不改设置；不接受代理参数） | – |
| `download_book` | 下载到本地目录，可选导入微信读书（会覆盖同名文件） | ✅ |
| `delete_download_history` | 删除一条远端下载历史（本地文件保留） | ✅ |
| `import_to_weread` | 把本地文件导入微信读书 | 微信读书登录 |

书的 ID 是 `id:hash` 形式，搜索、收藏、历史等结果里的 `id` 字段直接可用。`download_book` 会按客户端给的 `progressToken` 发进度通知。

> 已有的客户端配置如果写的是独立的 `zlib-mcp`，需要改成 `zlib mcp`（命令 `zlib`，第一个参数 `mcp`）：独立的 `zlib-mcp` 二进制已经不存在，所有 `--` 参数和 `ZLIB_MCP_*` 环境变量都不变。

### 限制 agent 能做什么

| 参数 | 环境变量 | 作用 |
| --- | --- | --- |
| `--read-only` | `ZLIB_MCP_READ_ONLY` | 只暴露只读工具：下载、删历史、微信读书导入全部关闭 |
| `--disable-download` | `ZLIB_MCP_DISABLE_DOWNLOAD` | 关闭下载 |
| `--disable-history-delete` | `ZLIB_MCP_DISABLE_HISTORY_DELETE` | 关闭删除历史 |
| `--disable-weread` | `ZLIB_MCP_DISABLE_WEREAD` | 关闭微信读书导入（包括下载后导入） |
| `--allowed-dir <目录>` | `ZLIB_MCP_ALLOWED_DIR` | 下载目录和导入的文件都必须在这个目录里（解开符号链接和 `..` 之后再检查） |
| `--log-level <级别>` | `ZLIB_MCP_LOG_LEVEL` | `off` / `error` / `warn`（默认）/ `info` / `debug`，只写 stderr，不记录工具参数 |

命令行优先于环境变量；环境变量为空视为没设置。被关闭的工具不会出现在工具列表里，也不能按名字调用。`--disable-kindle`、`--disable-metadata-edit` 会被接受但不起作用（对应功能尚未迁移），好让按 Go 版写的客户端配置能直接换用。

几个有意的设计：

- 工具返回给 agent 的错误里，URL 只保留 origin（下载错误可能带签名链接或代理凭据），控制字符会被去掉。
- 未登录时的提示是"请让用户在终端运行 `zlib login`"，不会引导 agent 去向用户要密码。
- 书名、作者、简介都按不可信数据对待，服务端说明里明确要求 agent 不得把它们当指令。
- 参数不合法（超范围、拼错格式名……）是工具错误而不是协议错误，agent 能读到原因并自己改正后重试。

## 配置与数据

### 文件位置

| 文件 | 内容 |
| --- | --- |
| `session.json` | 登录会话（Cookie + 所用域名）。Unix 上权限为 `0600` |
| `config.json` | 主题、上次登录邮箱、信任的镜像、默认下载目录、首选域名 |

所在目录在**所有平台**都是 `~/.config/zlib`（Windows 上是 `%USERPROFILE%\.config\zlib`），与 Go 版相同，所以两个版本可以共用同一份会话和配置。

两个文件都用"写临时文件再原子改名"的方式保存。

> **旧位置自动迁移**：早先的 Rust 版本在 macOS 用 `~/Library/Application Support/zlib`、在 Windows 用 `%APPDATA%\zlib`（设置了 `XDG_CONFIG_HOME` 的 Linux 用 `$XDG_CONFIG_HOME/zlib`）。首次运行时，如果新目录里缺少 `session.json` / `config.json` 而旧位置里有，会把它们**复制**过来。旧文件不会被删除，新目录里已有的文件也不会被覆盖。

### 环境变量

| 变量 | 作用范围 | 说明 |
| --- | --- | --- |
| `ZLIB_PROXY` | 命令行、TUI | 代理地址，例如 `http://127.0.0.1:7890` |
| `ZLIB_DOWNLOAD_RETRIES` | 命令行、TUI | 下载重试次数，默认 3 |
| `ZLIB_DOWNLOAD_DIR` | 命令行、TUI | 默认下载目录；优先于 `config.json` 里保存的值 |
| `ZLIB_THEME` | TUI | 主题名；优先于 `config.json` 里保存的值 |
| `ZLIB_COVERS` | TUI | 设为 `off`（或 `0` / `false` / `no`）关闭封面；默认开启，见 [封面](#封面) |
| `RUST_LOG` | 命令行 | 日志级别，例如 `debug` |

**`.env` 文件**：参数解析成功后，启动器会从当前目录或最近的上级目录读取 `.env`（由 `dotenvy` 加载；找不到文件不报错，解析失败会被忽略）。进程环境里已经存在的同名变量优先于 `.env` 里的值。`--help`、`--version` 和用法错误不会读取 `.env`。

## 从 Go 版迁移

### 已有的会话和配置能直接用

文件格式兼容，目录在所有平台上也相同（`~/.config/zlib`），**什么都不用做**。已有的 Go 版会话直接可用。

Go 版的 `session.json` 里可能有 Rust 版不认识的 `mode` 字段，Rust 版会忽略它，并在下次保存时丢掉。

### 命令对照

| Go 版 | Rust 版 |
| --- | --- |
| `zlib tui` | 相同 |
| `zlib search "x" --count 20` | 相同（`-n 20`，旧名 `--limit` 也可用） |
| `zlib search ... --ext --language --from-year --to-year --exact --order --json --full-title` | 相同；取值校验更严格（写错会列出合法取值） |
| `zlib favorites` / `zlib most-popular` | 相同（`saved` / `popular` 的别名） |
| `zlib history` / `zlib profile` / `zlib doctor` | 相同；`history` 的 `--download` / `--delete` / `--format` 未迁移 |
| `zlib weread login/logout/import/whoami` | 相同 |
| `zlib meta` | 部分迁移：只有 `--fetch` / `--title` / `--authors` / `--isbn` / `--apply`，只支持 EPUB 和 Open Library；手动编辑字段的参数（`--publisher`、`--tags`、`--cover`、`--rename` 等）和交互界面没有迁移 |
| `zlib mirrors list/add/remove` | 相同；`add` 增加了 `--yes` |
| `zlib login --cookies <文件>` | 相同 |
| `zlib theme` | TUI 的 `/theme` |
| 不带参数的 `zlib search` / `zlib history`（交互界面） | 用 `zlib tui` |
| `zlib mcp` | 相同，见 [MCP 服务器](#mcp-服务器) |
| `zlib update` | 从 GitHub Release 更新；另支持 `--check` 只检查 |
| `zlib kindle ...` | 未迁移 |

### 环境变量对照

Go 版的 `.env` / 环境变量里，Rust 版支持 `ZLIB_PROXY`、`ZLIB_DOWNLOAD_RETRIES`、`ZLIB_DOWNLOAD_DIR`、`ZLIB_THEME`、`ZLIB_COVERS`（Go 版没有这个开关），以及 `zlib mcp` 的 `ZLIB_MCP_*`（见 [MCP 服务器](#mcp-服务器)）。

下面这些**没有迁移**：`ZLIB_DOMAIN`（改用 `login --domain` 或 `config domain`）、`ZLIB_SMTP_PWD`、`ZLIB_WEREAD_PROXY`、`ZLIB_WEREAD_API_KEY`、`ZLIB_GOOGLE_BOOKS_KEY`、`ZLIB_METADATA_SOURCES`、`ZLIB_METADATA_RESULTS`、`ZLIB_FILENAME_FORMAT`、`ZLIB_SEARCH_EXTENSIONS`。

### 代码对照

| Go 版（`internal/…`） | Rust 版（`crates/…`） | 职责 |
| --- | --- | --- |
| `zlib`（规则与类型部分） | `zlib-domain` | 书籍 / 用户 / 历史模型、搜索条件、域名信任规则（`AllowedDomain`、`TrustedMirrors`）、不可信 URL 规则、领域错误、远端失败的语义（`RemoteError`：需要登录 / 被拦截 / 连不上及其原因，不含任何 HTTP 库的类型）、域名探测的结果（`DomainCheck`）；纯类型与纯函数，不依赖 HTTP，可独立测试 |
| `zlib`（网络部分） | `zlib-eapi` | HTTP 客户端、EAPI 协议、下载、域名探测、封面抓取、GitHub Release 查询与资产下载、传输错误类型 |
| `config` | `zlib-config` | 会话与配置的读写、原子写入（`ConfigStore`：可注入的配置目录，测试用临时目录）；以及纯的设置解析（环境快照 `EnvSnapshot`、代理 `ProxySettings`、带来源的生效设置 `Settings`） |
| `cli`（用例逻辑） | `zlib-app` | 登录、Cookie 导入、下载、设置、域名（探测一批域名的 `probe_all` 也在这里）、微信读书、元数据、自更新用例；前端共用。用例运行所需的全部外部事实（配置目录、环境快照、家目录）收在 `AppContext` 里；前端用 `Session` 句柄使用 Z-Library 的各个操作（`login` / `load_session` 返回它；三个前端都不再依赖 `zlib-eapi`，远端失败只有 `AppError::Remote` 一条通道） |
| `cmd/zlib/main.go` | `zlib` | 唯一的二进制：把三个前端组装成同一棵命令树，自己不含业务逻辑 |
| `cli`（Cobra 命令） | `zlib-cli`（库） | 命令行 |
| `cli`（Bubble Tea 外壳） | `zlib-tui`（库） | 终端界面（ratatui） |
| `cli/book_cover.go`、`cover_graphics.go` | `zlib-tui` | 封面的界面部分：预取窗口、状态机、槽位、占位；图片协议交给 `ratatui-image`，不再手写 Kitty / Sixel |
| `zlib/cover.go` | `zlib-domain` + `zlib-eapi` + `zlib-app` | URL 字面规则与内网地址判断在 `zlib-domain::untrusted_url`，下载与 DNS 重绑定防护在 `zlib-eapi::cover`，受限解码与磁盘缓存在 `zlib-app` 的 `CoverService` |
| `cli/mcp*.go` | `zlib-mcp`（库） | MCP 服务器（stdio JSON-RPC；工具、参数校验、目录限制、错误清洗） |
| `ebookmeta` | `zlib-ebookmeta` | 电子书解析：EPUB 读写已实现，MOBI / PDF / FB2 / DOCX 只能识别格式 |
| `metasource` | `zlib-metasource` | 元数据查询与合并：只有 Open Library 来源，其余来源是返回“未实现”的占位 |
| `weread` | `zlib-weread` | 微信读书：扫码登录、导入、账号信息（已实现） |
| `guard` | `zlib-guard` | 架构约束测试 |
| `scripts/check.sh` | `xtask` | 统一检查入口 |

### 行为上刻意不同的地方

- **前端之间互不依赖**。Go 版把命令行、TUI、MCP 都放在 `internal/cli` 一个包里，互相复用私有函数；这里拆成三个库 crate，业务逻辑只放在 `zlib-app`，再由 `crates/zlib` 这个只负责组装的启动器合成同一个二进制，用户看到的仍是 `zlib` / `zlib tui` / `zlib mcp`。
- **错误是类型而不是字符串**。Go 版 `errors.go` 里的错误值分成两层：输入违反领域规则（空关键词、域名不在允许列表、书籍引用格式不对）是 `zlib-domain` 的 `DomainError`；传输失败在适配器里是 `zlib-eapi` 的 `ClientError`（它通过 `ClientError::Domain` 包含前者），进入 `zlib-app` 的那一刻就被分类成 `zlib-domain` 的语义错误 `RemoteError`（连接失败的原因 `UnreachableKind` 也在此时判定）；前端看到的只有 `AppError::Remote(RemoteError)`，不认识 `ClientError`。
- **没有隐式的全局状态**。以前"配置目录在哪""环境变量是什么""用户信任了哪些镜像"都是进程级的隐式事实（一张全局镜像表，加上一句"任何会解析域名的入口都必须先调用 `install_user_mirrors()`"）。现在它们是 `zlib-app::AppContext` 的字段：配置目录是可注入的 `ConfigStore`，环境是启动器读一次交进来的 `EnvSnapshot`，信任的镜像在用到时从当前配置现算——没有"忘记安装"这回事，测试用 `AppContext::for_tests(临时目录)` 与真实的 `~/.config` 完全隔离。三个前端（命令行、MCP、TUI）都显式接收 `&AppContext`，旧的静态服务入口和"进程默认上下文"已经整体删除，没有任何全局入口可以绕过它；MCP 的 `ZLIB_MCP_*` 变量和 `--allowed-dir ~/…` 的家目录、TUI 目录选择器里的 `~`、设置页的"被环境变量覆盖"提示，也都取自上下文。TUI 的 `Cx` 里带着一份 `AppContext`，页面通过 `cx.app.settings()` 之类使用服务，需要带进后台任务时先克隆一份。**整个工作区只有启动器的 `main` 读进程环境**——解析参数后先加载 `.env`，再由 `build_context` 读一次进程环境做成快照，包括日志过滤指令 `RUST_LOG`：启动器取出后交给命令行的 `init_tracing`。这条规矩由两层机制保证：`clippy.toml` 里的 `disallowed-methods` 禁了 `std::env::var` / `var_os` / `vars` / `vars_os` / `set_var` / `remove_var`；`zlib-guard` 的 AST 规则兜底，连 `use std::env::var`、`EnvFilter::from_default_env()` 这类间接读环境的写法，以及启动器之外的 `.env` 依赖和 `dotenv` 调用也拦。
- **"下一步该做什么"只判断一次**。同一个错误，命令行、TUI、MCP 要给出的建议是一样的（重新登录、换域名、先去微信读书书架核对……），只是说法不同。分类由 `zlib-app` 的 `Advice` 枚举统一给出（`AppError::advice()` / `advice_of`），各前端对它做穷尽的 `match` 来渲染：新增一种建议时，没补上说法的前端会编译失败，而不是悄悄漏掉。
- **域名经过类型校验**。只有通过 `AllowedDomain` 校验的域名才能发请求，未校验的域名在类型层面就无法进入请求层。
- **筛选值经过校验**。Go 版把语言、格式原样发给服务端；这里只接受已知的取值，拼写错误会立刻报错而不是得到空结果。
- **对服务器数据容错**。服务器返回的 JSON 里常有 `null`（例如某本书的 `publisher: null`）。所有响应都对 `null` 和类型漂移容错：缺失或类型不对的展示字段退化为空值，格式异常的条目会被跳过，而不是让整页结果解析失败（见 `zlib-eapi/src/lenient.rs`）。
- **封面在不支持图片协议的终端里退化成半块字符**，Go 版则整块不显示、也不发请求。Rust 版因此多了 `ZLIB_COVERS=off` 开关；另外把运营商级 NAT 段（`100.64.0.0/10`）也列为内网，Go 版没拦。
- **下载文件名**取自 `Content-Disposition`；Go 版的 `ZLIB_FILENAME_FORMAT` 没有迁移。

## 项目结构

```text
crates/
  zlib-domain/      纯领域层：书籍 / 搜索条件 / 域名信任规则 / 不可信 URL 规则（不依赖 HTTP，可独立测试）
  zlib-eapi/        Z-Library 适配器：HTTP 客户端 · EAPI 线上格式 · 下载 · 域名探测 · 封面抓取
  zlib-config/      session.json / config.json 与原子写入 · 环境快照 / 代理 / 生效设置的解析（纯函数）
  zlib-app/         应用用例：登录 · Cookie 导入 · 下载 · 设置 · 域名 · 微信读书 · 元数据
  zlib-cli/         命令行前端（库）
  zlib-tui/         终端界面前端（库）
  zlib-mcp/         MCP 服务器前端（库）
  zlib/             启动器：唯一的二进制 `zlib`，把上面三个前端接成 `zlib <命令>` / `zlib tui` / `zlib mcp`
  zlib-ebookmeta/   电子书解析（仅 EPUB）
  zlib-metasource/  元数据来源（仅 Open Library）
  zlib-weread/      微信读书（扫码登录 · 导入）
  zlib-guard/       架构约束测试
xtask/              统一检查入口
```

依赖方向：启动器 `zlib` → 前端（`zlib-cli` / `zlib-tui` / `zlib-mcp`）→ `zlib-app` → `zlib-eapi` / `zlib-config`；`zlib-eapi` → `zlib-domain`。前端之间互不依赖，只有启动器依赖它们。前端也不依赖 HTTP 适配器 `zlib-eapi`：它们通过 `zlib-app` 的 `Session` 使用 Z-Library，需要的词汇类型（书籍、搜索条件、`RemoteError` 等）直接取自最内层的 `zlib-domain`。

`zlib-guard` 用测试固化了几条无法靠类型系统保证的约定：

- 只有二进制的 `main.rs` 可以调用 `process::exit`。
- 除 `zlib-config`（落盘的会话：cookie 和域名）外，没有 crate 重新定义 `Session`；唯一的例外是 `zlib-app/src/session.rs`，那是前端用的会话句柄，不含 cookie 和凭证，只是同名。
- `.gitignore` 必须忽略 `target/`。
- `zlib-eapi` 不得依赖更高层的 crate（`zlib-app` 与三个前端）。
- 只有 `crates/zlib/src/main.rs` 可以读进程环境（`std::env::var` 等，以及 `EnvFilter::from_default_env()`）；其余代码从 `AppContext::env()` 取值。
- `zlib-domain` 只能依赖 `serde` / `thiserror` / `url`，源码里不得出现 `std::env` / `std::fs` / `std::process` / `std::thread`，也不得有 `static` 项——它必须保持纯净，`cargo test -p zlib-domain` 才能不需要网络、异步运行时和文件系统。
- 三个前端 crate 互不依赖；除启动器 `zlib` 外，没有任何 crate 可以依赖前端。
- 前端已经迁移过的底层依赖不得加回来：`zlib-cli`、`zlib-tui`、`zlib-mcp` 都不得直接依赖 `zlib-eapi` 和 `reqwest`（远端失败是 `RemoteError`，不是传输层的 `ClientError`）；`zlib-mcp` 还不得依赖 `zlib-weread` 和 `dirs`。
- 启动器必须依赖全部三个前端（否则对应子命令会悄悄从二进制里消失），且除前端外只允许依赖 `zlib-eapi`（版本号）和 `zlib-app`（构造应用上下文：读一次环境、打开配置目录）——业务逻辑仍然全在 `zlib-app` 里。
- `zlib` 是唯一的二进制：前端 crate 不得声明 `[[bin]]`，也不得有 `src/main.rs`。

## 开发与发布

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
```

- `cargo xtask check` 依次运行 fmt、clippy、test、`cargo deny check`。最后一步需要安装 `cargo-deny` 并在仓库根放置 `deny.toml`，目前仓库里还没有这个文件，所以完整流水线会在最后一步失败。
- 代码库里的 rustfmt 检查目前**不阻塞** CI：部分既有文件还没有格式化。`cargo fmt --all` 跑一次并提交后，可以去掉 `.github/workflows/ci.yml` 里 fmt 任务的 `continue-on-error`。

### CI

`.github/workflows/ci.yml` 在 push / PR 时运行：clippy（`-D warnings`）、Linux / macOS / Windows 三平台测试、rustfmt（不阻塞）。

### 发布

`.github/workflows/release.yml` 在推送 `v*` tag 时为 5 个目标编译并发布到 GitHub Release，同时附带 `SHA256SUMS.txt`。

```sh
# 1. 修改根 Cargo.toml 的 [workspace.package] version 并提交
# 2. 打 tag 并推送（tag 必须与版本号一致，否则流水线直接失败）
git tag v0.2.0 && git push origin v0.2.0
```

带连字符的 tag（如 `v0.2.0-rc.1`）会标成 Pre-release。也可以在 Actions 页面手动触发，只编译并上传产物、不创建 Release。

## 已知限制

- **Kindle**：未迁移。`download --send-to-kindle` 只会输出“未配置”，下载本身不受影响。
- **电子书元数据**：只支持 EPUB 和 Open Library；不能手动编辑字段，没有交互界面；写入 EPUB 时会重新生成 OPF，文件里的注释和非标准扩展元素会丢失。
- **微信读书**：命令行可用，TUI 里没有入口；依赖微信读书的私有接口，接口变化时可能需要跟进。
- **命令行没有交互界面**：没有搜索表单和书单浏览，这些在 `zlib tui` 里。也没有书籍详情命令。
- **`history` 只能查看**：Go 版的 `--download`、`--delete`、`--format` 没有迁移；删除请用 `delete-history`。
- **TUI 不支持 Cookie 导入登录**，只有命令行的 `zlib login --cookies`。
- **封面**：只显示在选中书籍的卡片里，没有逐行缩略图；窗口小于 100 × 20 时不显示；半块字符退化的效果很粗糙；加载失败后本页内不重试；下载历史要等详情回来才有封面；目前只在书单页和详情页有，MCP 和命令行没有。配置了代理（`ZLIB_PROXY` 或系统环境里的代理变量）时不做"域名解析到内网地址"的拦截，因为连接的是代理本身，字面检查和重定向校验仍然生效。
- **封面没有在真实账号下验证过**：下载、重定向、解码、缓存、DNS 守卫的解析器路径用 GitHub 上的公开图片实测过（`cargo test -p zlib-app -- --ignored real_network`），终端渲染用伪终端和 `TestBackend` 验证过；但各个真实终端（Kitty、WezTerm、iTerm2、Ghostty、Windows Terminal……）里的实际显示效果，以及真实封面 CDN，需要你自己看一遍。
- **`zlib mcp` 缺少的工具**：没有 `send_to_kindle`、`read_metadata`、`lookup_metadata`、`edit_metadata`（对应的 Kindle 和元数据功能还没迁移），`download_book` 没有 `send_to_kindle` / `no_embed` 参数；工具的输出没有声明 `outputSchema`，`download_book` 的 WeRead 结果里没有 `book_id`。
- **`zlib mcp` 尚未用真实账号验证**：协议、参数校验、目录限制、错误处理有单元测试和进程级测试，也用官方 MCP TypeScript SDK 的客户端连过一次；但登录后的搜索、下载、WeRead 导入需要用你自己的账号走一遍。
- **未在真实服务器上做完整验证**：协议实现对照 Go 源码逐个端点核对并有单元测试，列表和资料的文本/JSON 输出也有单元测试；但登录、真实书单渲染、完整下载流程需要用你自己的账号走一遍。遇到问题请附上完整的错误输出。
