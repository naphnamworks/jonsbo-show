<p align="center">
  <img src="assets/logo.png" width="110" alt="NAPH-AIOshow Logo" />
</p>

<h1 align="center">NAPH-AIOshow</h1>

**1 file `.exe` duy nhất (~1.4 MB)** viết bằng Rust thay thế cho `JONSBO PC Monitor` (293 MB Electron) trên các dòng tản nhiệt màn hình số **Jonsbo / Ocypus / Ruituo** (`USB HID VID 5131`) — tích hợp sẵn **Cửa sổ ứng dụng native Windows**, **Windows Service**, **Icon khay hệ thống (System Tray)** và **Desktop Widget**.

---

## Cách cài đặt (Chỉ 2 bước, không cần giải nén)

1. Tải đúng 1 file **`NAPH-AIOshow.exe`** tại mục **[Releases](https://github.com/naphnamworks/jonsbo-show/releases)**.
2. **Bấm đúp `NAPH-AIOshow.exe`** → tùy chọn **Thư mục lưu file** (mặc định `C:\Program Files\NAPH-AIOshow`, có nút *Chọn thư mục...*) → bấm nút xanh **「Cài đặt & Tự chạy cùng Windows」** → bấm **Yes** (chỉ 1 lần duy nhất).

Xong! App sẽ tự cài driver **PawnIO** (an toàn với Riot Vanguard), tự đăng ký **Windows Service** chạy ngầm từ lúc mở máy (không bao giờ hiện popup bấm OK nữa), tự bật **Icon khay hệ thống (System Tray)** và tạo biểu tượng **NAPH-AIOshow** ở Start Menu.

> **Muốn đổi °C/°F, bật Widget màn hình hoặc gỡ cài đặt:** Mở **NAPH-AIOshow** từ Start Menu (hoặc gỡ trực tiếp trong *Windows Settings → Apps*). Đóng tab giao diện bất cứ lúc nào, Service vẫn tự chạy ngầm.

### Desktop Widget tích hợp sẵn
* Bật ngay trong giao diện **NAPH-AIOshow** (nút **Mở Widget**) — không tốn thêm RAM trình duyệt (~2 MB RAM native Win32, bo góc chuẩn Windows 11).
* Hỗ trợ 2 kiểu: **Đầy đủ (CPU · GPU · RAM)** và **Thu gọn (Compact Pill)**, kéo thả tự nhớ vị trí, chuột phải để ghim trên cùng / chỉnh độ mờ / đổi °C-°F, và tùy chọn **Tự mở Widget cùng Windows** (không hỏi UAC).

---

## So với phần mềm gốc

| Tính năng | JONSBO PC Monitor gốc | **NAPH-AIOshow** |
|---|---|---|
| Tải về & cài đặt | Bộ cài ~293 MB (Electron + .NET) | **1 file duy nhất ~450 KB** |
| RAM chạy ngầm | ~180 MB | **~2.5 MB** |
| Hỏi bấm OK / UAC khi mở máy | Mỗi lần khởi động Windows | **0 lần** (Windows Service) |
| Tương thích Anti-Cheat | Driver cũ dễ bị chặn | **PawnIO** ký số WHQL — an toàn với **Riot Vanguard** |
| CPU hỗ trợ | AMD / Intel | **Tự động nhận diện AMD Ryzen (1000–9000) & Intel Core (Gen 6–15 / Ultra)** |

---

## Thiết bị tương thích (Tự nhận diện, không cần chọn model)

| VID:PID | Dòng thiết bị | Trạng thái |
|---|---|---|
| `5131:2007` | **Jonsbo Digital Display** *(TH-240, TH-360, CR-series...)* | Đã test thực tế trên **Jonsbo TH-240 Black** (Win 11 + Ryzen 7 7700X) |
| `5131:2009` | **Ocypus Digital Display** | Hỗ trợ theo giao thức chuẩn 64-byte |
| `5131:200A` | **Ruituo Digital Display** | Hỗ trợ theo giao thức chuẩn 64-byte |

> Lưu ý: Hỗ trợ các màn hình số USB HID dùng `JONSBO PC Monitor`; không áp dụng cho màn hình phụ LCD phát ảnh/GIF cắm HDMI (như D31/D41 Screen hay DS8).

---

## Tự build từ mã nguồn

```powershell
cargo build --release
# File thành phẩm: target\release\NAPH-AIOshow.exe
```

## Giấy phép & Ghi nhận

* Mã nguồn `NAPH-AIOshow`: **MIT License** ([LICENSE](LICENSE)).
* Module PawnIO nhúng sẵn (`assets/AMDFamily17.bin`, `assets/IntelMSR.bin`): **LGPL-2.1-or-later** từ `namazso/PawnIO.Modules` ([THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)).
