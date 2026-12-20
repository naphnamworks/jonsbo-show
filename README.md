# NAPH-AIOshow

Phần mềm **Windows Service siêu nhẹ viết bằng Rust** thay thế hoàn toàn cho `JONSBO PC Monitor` (293 MB Electron) trên các dòng tản nhiệt màn hình số **Jonsbo / Ocypus / Ruituo** (`USB HID VID 5131`).

---

## Điểm nổi bật

| Tính năng | JONSBO PC Monitor gốc | **NAPH-AIOshow** |
|---|---|---|
| Dung lượng | ~293 MB (Electron + .NET) | **~350 KB** (1 file `.exe` duy nhất) |
| RAM chạy ngầm | ~180 MB (2 tiến trình) | **~2.5 MB** |
| Khởi động cùng Windows | Phải bấm **OK / Yes (UAC)** mỗi lần mở máy | **Windows Service tự chạy từ lúc boot, 0 popup** |
| Tương thích Anti-Cheat | Driver cũ dễ bị chặn | Dùng **PawnIO** ký số WHQL — an toàn với **Riot Vanguard** & Defender |
| Hỗ trợ CPU | AMD / Intel | **Tự động nhận diện AMD Ryzen (1000–9000) & Intel Core (Gen 6–15 / Ultra)** |
| Giao diện điều khiển | Cửa sổ Electron nặng | **Control Panel nhẹ** (`MO-UI.bat`), mở lúc cần chỉnh °C/°F rồi đóng lại |

---

## Thiết bị tương thích (Tự nhận diện, không cần chọn model)

App tự động quét USB HID và gửi đầy đủ khung 64 byte (CPU Temp, CPU %, GPU Temp/%, RAM %, Ngày/Giờ) ở nhịp **200 ms (5 Hz)** chống nháy `88°`:

| VID:PID | Hãng / Dòng | Trạng thái |
|---|---|---|
| `5131:2007` | **Jonsbo Digital Display** *(TH-240, TH-360, CR-series...)* | Đã test thực tế trên **Jonsbo TH-240 Black** (Windows 11 + Ryzen 7 7700X) |
| `5131:2009` | **Ocypus Digital Display** | Hỗ trợ theo giao thức chuẩn (cần anh em test thêm) |
| `5131:200A` | **Ruituo Digital Display** | Hỗ trợ theo giao thức chuẩn (cần anh em test thêm) |

> **Lưu ý:** App dành cho dòng màn hình số USB HID sử dụng `JONSBO PC Monitor`. Không áp dụng cho màn hình LCD hiển thị ảnh/GIF cắm HDMI (như case D31/D41 Screen hay DS8).

---

## Cài đặt nhanh (1 click)

1. Tải bản `.zip` mới nhất tại mục **[Releases](https://github.com/naphnamworks/jonsbo-show/releases)** và giải nén.
2. Bấm đúp file **`CAI-DAT.bat`** → bấm **Yes** ở hộp thoại UAC (chỉ 1 lần duy nhất lúc cài).
   * Script sẽ tự cài driver **PawnIO** (nếu máy chưa có), copy app vào `C:\Program Files\NAPH-AIOshow\` và bật Windows Service **`NAPHAIOshow`**.
3. Xong! Từ lần mở máy sau, màn hình tản nhiệt sẽ tự sáng và hiển thị nhiệt độ CPU ngay từ màn hình khóa Windows.

### Mở bảng điều khiển (đổi °C/°F, xem thông số, test LED)
* Mở Start Menu → tìm **`NAPH-AIOshow`** (hoặc bấm đúp `MO-UI.bat`).
* Chỉnh xong cứ đóng tab trình duyệt, Service nền vẫn chạy ngầm siêu nhẹ.

### Gỡ cài đặt
* Bấm đúp **`GO-CAI-DAT.bat`**.

---

## Dành cho lập trình viên (Tự build từ mã nguồn)

Yêu cầu: Rust toolchain (`stable-x86_64-pc-windows-msvc`).

```powershell
# Build bản release (ra file dist\naph-aioshow.exe)
.\scripts\build.ps1

# Kiểm tra thiết bị HID, CPU (AMD/Intel PawnIO) và GPU NVIDIA
.\dist\naph-aioshow.exe --probe

# Đẩy thử 1 con số bất kỳ xuống màn hình LED
.\dist\naph-aioshow.exe --test 68

# Chạy trực tiếp trên terminal (cần quyền Admin để đọc PawnIO)
.\dist\naph-aioshow.exe --console

# Mở giao diện điều khiển trực tiếp
.\dist\naph-aioshow.exe --ui
```

---

## Giấy phép & Ghi nhận

* Mã nguồn `NAPH-AIOshow`: **MIT License** (xem [LICENSE](LICENSE)).
* Module PawnIO nhúng sẵn (`assets/AMDFamily17.bin`, `assets/IntelMSR.bin`): **LGPL-2.1-or-later** từ `namazso/PawnIO.Modules` (chi tiết trong [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)).
