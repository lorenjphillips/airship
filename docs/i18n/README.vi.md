<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Chạy các tác tử Claude Code và Codex trên máy của bạn, từ một CLI và ứng dụng Mac thuần native.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#cài-đặt)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#bắt-đầu-trong-năm-phút)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · **[Tiếng Việt](README.vi.md)** · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="Chat với diff của công cụ và các tác tử trên nhiều host">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Chat với Explorer và tham chiếu tệp trong ô soạn tin">
</picture>

<details>
<summary>Phê duyệt ngay trong chat và hộp thư của cụm máy</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="Chat tạm dừng tại thẻ phê duyệt với các lựa chọn đánh số">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="Cửa sổ chính với nhiều host, unit và quyết định chờ con người">
</picture>

</details>

## Chức năng

- **Giữ tác tử chạy liên tục.** Quản lý phiên (unit) trong tmux trên macOS và Linux, tại máy hoặc qua ssh. Không cần dịch vụ chuyển tiếp, tài khoản Airship hay daemon Airship.
- **Làm việc trong chat native.** Đọc hội thoại, xem diff của công cụ và trả lời yêu cầu phê duyệt ngay tại chỗ. Terminal chỉ cách một cú nhấp. Duyệt tệp cục bộ và kéo vào chat; tải lên máy từ xa thông qua CLI.
- **Thấy ngay việc cần bạn.** Một hộp thư cho quyết định của con người, hộp thoại quyền hạn và lỗi. Tác tử đề xuất, con người trả lời, câu trả lời được chuyển nguyên văn.
- **Phân chia công việc giữa các máy.** Bố trí unit theo tài nguyên, dùng Git worktree và chuyển không gian làm việc, phiên và quyết định giữa các host, có kiểm tra trước, xác minh đích và hoàn tác khi an toàn.
- **Kiểm soát ngữ cảnh và quy trình.** Làm mới Claude với bản bàn giao đã lưu; nén ngữ cảnh Codex tại ngưỡng đã cấu hình. Dùng framework đi kèm hoặc framework riêng.
- **Thao tác bằng bàn phím.** Menu, chú giải và bảng lệnh hiển thị phím tắt xuyên suốt ứng dụng Mac. Nhấn ⌘/ để mở bảng tra cứu có tìm kiếm.

## Cài đặt

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

Để kiểm tra trước nội dung thiết lập:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Dùng `init --no-scheduler` để tự quản lý tick. Những lần `init` sau giữ nguyên lựa chọn này; `init --scheduler` bật lại lịch chạy. Thiết lập ghi các tích hợp vào `~/.airship/install.json`. `uninstall --keep-data` gỡ các tích hợp đã ghi nhận và chưa bị sửa, đồng thời từ chối xóa unit đang chạy nếu không có yêu cầu rõ ràng. Xem [thiết lập và gỡ cài đặt](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Ứng dụng Mac

Yêu cầu **macOS 15+**. Tải `Airship-<version>.dmg` từ [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest), kéo Airship vào Applications, mở bản đã cài và chọn **Install and set up**. Ứng dụng kèm CLI tương ứng, kiểm tra Airship CLI và tmux, đồng thời hướng dẫn về các phụ thuộc còn thiếu. Chọn System, Light hoặc Dark trong Settings → Appearance.

Với Homebrew, tải cask của bản phát hành và cài tệp cục bộ:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Xem [cách dùng cask cục bộ](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). DMG và cask cần bản phát hành đã ký được công bố; các sản phẩm CI chưa ký dành cho phát triển. Biên dịch từ mã nguồn cần Swift 6 và macOS SDK; kiểm thử ứng dụng và phát hành universal cần Xcode đầy đủ:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Bản biên dịch từ mã nguồn mặc định được ký ad-hoc. Xem [hướng dẫn ứng dụng](../../app/AGENTS.md), [hệ thống thiết kế](../../docs/design/system.md) và [bộ dựng ảnh xem trước bằng dữ liệu giả lập](../../app/Preview/README.md). Tất cả ảnh chụp trên dùng dữ liệu giả lập.

## Bắt đầu trong năm phút

Thử quy trình mà không cần thông tin đăng nhập hay CLI tác tử. Chuyến hướng dẫn tạo unit và tệp tạm, minh họa quyết định và việc chuyển nguyên văn câu trả lời, rồi dọn sạch:

```sh
airship tour --runtime stub
```

Để làm việc thực tế, xác thực runtime rồi chạy trong một kho mã:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Dùng `--runtime codex` cho Codex. Thêm máy qua bí danh ssh có sẵn (thay `worker-ssh`):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` triển khai Airship; bạn vẫn tự cài và đăng nhập runtime. Kiểm tra bằng `airship move check helper --to box-a`, rồi chuyển bằng `airship move helper --to box-a`. `airship evacuate box-a --dry-run` xem trước kế hoạch chuyển khỏi host, không gồm orchestrator trừ khi được yêu cầu. Xem [di chuyển và khôi phục](../../docs/spec/moves.md).

## Quyền hạn

Mỗi host mặc định dùng **Asks first (hỏi trước)** (`ask`). Claude dùng `acceptEdits`: chỉnh sửa thông thường có thể thực hiện ngay, còn lệnh ngoài phạm vi được phép sẽ hỏi. Codex dùng sandbox workspace-write và phê duyệt theo yêu cầu. Hộp thoại tạm dừng công việc và đánh dấu cần bạn xử lý; lane không tương tác báo các hành động bị từ chối trong kết quả thay vì chờ nhập liệu.

**Full Access (không giám sát)** bỏ phê duyệt và sandbox của runtime. Công cụ có quyền truy cập của người dùng bạn, gồm thông tin xác thực và dịch vụ mạng. Đây là lựa chọn theo từng host; cơ chế chỉ cho con người trả lời không phải sandbox bảo mật. Kiểm tra trước khi bật:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Thay đổi có hiệu lực khi khởi động lại: `--apply idle` chờ lần sẵn sàng kế tiếp trong cùng hội thoại; `--apply now` ngắt lượt hiện tại. Không có `--apply`, việc nới quyền chờ lần khởi động lại tiếp theo. Hãy kiểm tra huy hiệu unit cho đến lúc đó. Phiên được tiếp quản tại chỗ bị bỏ qua; host không liên lạc được giữ chính sách cuối cùng và được đánh dấu cũ. Khi chuyển, dùng chính sách của đích. **Auto-review (tự xét duyệt)** (`auto`) dùng cơ chế xét duyệt phê duyệt của runtime nếu hỗ trợ, nếu không trở về `ask`. Bảng Permissions của host trong ứng dụng hiển thị cùng thiết lập và tác động. Xem [các chế độ quyền hạn](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Framework

Framework `default` đi kèm cung cấp chỉ dẫn điều phối, lane build/review/resolve/gate, cấp cấu hình, runner, nội dung làm mới ngữ cảnh và kiểm tra tick. Khám phá bằng `airship role ls` và `airship framework describe`. Orchestrator điều phối công việc; lane chạy một nhiệm vụ có giới hạn; agent là phiên đa dụng. Orchestrator bật làm mới ngữ cảnh; lane không thể yêu cầu quyết định. Tick xử lý sức khỏe, chuyển giao, khởi động lại và kiểm tra framework; `tick --fast` chạy các kiểm tra thường xuyên.

Mở rộng thành phần bằng `framework new`, tạo bản sao độc lập đầy đủ bằng `framework eject`, hoặc chọn thư mục bằng `framework use`. `airship framework use none` vẫn giữ phiên, quyết định, làm mới ngữ cảnh và di chuyển. Chạy lane lệnh thông thường bằng `airship lane run checks -- make test`. Xem [ví dụ framework](../../docs/framework-example.md).

## Điều khiển từ tác tử và script

`airship guide` điều chỉnh hướng dẫn theo bên gọi và cấu hình. `airship commands --json` cung cấp lệnh, cờ, schema và siêu dữ liệu `agent_safe`. Dùng bước kiểm tra sẵn sàng thay vì gõ thẳng vào tmux:

```sh
airship start worker --runtime codex --worktree --json
airship wait worker --until ready --timeout 60 --json
airship send worker --text "Review the tests" --queue --json
# Adopt an existing pane listed in status.
airship adopt default:%7 --as existing --in-place --json
# Outside agents request a human answer and poll for it.
airship ask --as nightly --question "Run the extended checks?" --rec "Run them" --json
airship decisions get "$decision_id" --wait 60 --json
```

Gán `decision_id` bằng id được trả về. Tác tử tuyệt đối không được trả lời quyết định hay bịa thông điệp của người vận hành. Con người trả lời trong ứng dụng hoặc từ shell bên ngoài bằng `airship answer <decision-id> --accept --operator`.

JSON dùng lớp bao `airship/v1`: `ok`, `data`, `warnings` và khi thất bại có `error` chứa `kind`, `code`, `message`, `hint`. Luồng phát sự kiện trước lớp bao cuối; theo dõi trạng thái chạy đến khi dừng. Không lệnh nào yêu cầu nhập tương tác, ngoại trừ `attach`. Mã thoát 0 là thành công; 1–4 là lỗi nội bộ, cách dùng, tài nguyên, không tìm thấy; 5–9 là chưa sẵn sàng, từ chối, không liên lạc được, kết quả một phần, mục tiêu không rõ; 10–13 là khôi phục hoặc tiến độ di chuyển; 14 là lỗi framework. Xử lý `error.code` và gợi ý; không thử lại thao tác ghi một cách mù quáng. Xem [giao thức truyền thông](../../docs/protocol.md) và [tham chiếu CLI](../../docs/cli.md).

## Mô hình và ngữ cảnh

Mặc định, mỗi runtime tự chọn mô hình. Tìm id từ các CLI đã cài:

```sh
airship models ls
airship models defaults
airship models use claude '<model>' --role orchestrator
airship models use codex '<model>' --role lane
airship models ctx claude 70%
airship models ctx codex auto
# Only if discovery cannot determine your chosen model's window:
airship config set models.claude.windows '{"<model>": 200000}'
```

Thay `<model>` bằng lựa chọn của bạn. Dùng `--host box-a` cho mặc định của host, hoặc `start --model` / `--effort` / `--ctx-limit` cho một unit. `models ctx` điều khiển ngưỡng làm mới/nén, không phải cửa sổ tối đa. Nếu không phát hiện được cửa sổ, đặt `models.<runtime>.windows` thành ánh xạ JSON từ id đến số token. Mặc định áp dụng cho lần khởi chạy sau; `airship set` thay đổi unit hiện có. Xem [cách xác định mô hình và ngữ cảnh](../../docs/spec/config.md#7-models-and-context).

## Tài liệu và đóng góp

- [Tham chiếu CLI](../../docs/cli.md) · [Giao thức JSON](../../docs/protocol.md)
- [Kiến trúc](../../docs/spec/00-architecture.md) · [cấu hình](../../docs/spec/config.md) · [runtime](../../docs/spec/runtimes.md)
- [Ví dụ framework](../../docs/framework-example.md) · [di chuyển](../../docs/spec/moves.md) · [ứng dụng Mac](../../docs/spec/app.md) · [kiểm thử](../../docs/spec/testing.md)
- [Đóng góp](../../CONTRIBUTING.md) · [chỉ dẫn cho tác tử](../../AGENTS.md) · [bản dịch](../../docs/i18n/CONTRIBUTING.md)
- [Phát hành](../../docs/releasing.md) · [báo cáo lỗ hổng riêng tư](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## Giấy phép

[MIT](../../LICENSE). Xem [thông báo bên thứ ba](../../THIRD_PARTY_NOTICES.md) để biết giấy phép các phụ thuộc của terminal. Được xây dựng bởi Marker.
