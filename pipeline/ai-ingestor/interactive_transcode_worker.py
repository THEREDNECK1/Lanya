import argparse
import ctypes
import os
import shutil
import subprocess
import tempfile
import time
import tkinter as tk
from pathlib import Path

try:
    ctypes.windll.shcore.SetProcessDpiAwareness(2)
except Exception:
    try:
        ctypes.windll.user32.SetProcessDPIAware()
    except Exception:
        pass

VIDEO_EXTS = {".mp4", ".mov", ".mkv", ".m4v", ".mxf"}
processed_files = set()


def _xml_escape(text: str) -> str:
    return (
        text.replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace('"', "&quot;")
        .replace("'", "&apos;")
    )


def send_windows_toast(title: str, message: str) -> None:
    if os.name != "nt":
        return
    t_esc = _xml_escape(title)
    m_esc = _xml_escape(message)
    ps_script = (
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; "
        "[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null; "
        "$xml = New-Object Windows.Data.Xml.Dom.XmlDocument; "
        f"$xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{t_esc}</text><text>{m_esc}</text></binding></visual></toast>'); "
        "$toast = [Windows.UI.Notifications.ToastNotification]::new($xml); "
        "$notifier = [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Lanya'); "
        "$notifier.Show($toast)"
    )
    try:
        creationflags = getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000)
        subprocess.Popen(
            [
                "powershell.exe",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                ps_script,
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=creationflags,
        )
    except Exception as exc:
        print(f"[!] Toast notification warning: {exc}")


def run_transcode(
    file_path: Path,
    proxies_dir: Path,
    originals_dir: Path,
    codec_choice: str,
    res_choice: str,
    fps_choice: str,
) -> None:
    ext = ".mov" if codec_choice in ("prores_ks", "dnxhr_lb") else ".mp4"
    proxy_name = f"{file_path.stem}_proxy{ext}"
    target_proxy = proxies_dir / proxy_name
    target_original = originals_dir / file_path.name

    proxies_dir.mkdir(parents=True, exist_ok=True)
    originals_dir.mkdir(parents=True, exist_ok=True)

    print("\n[>>>] Staging input file locally...")
    temp_dir = Path(tempfile.gettempdir())
    local_in = temp_dir / f"ingest_in_{file_path.name}"
    local_out = temp_dir / f"ingest_out_{proxy_name}"

    try:
        shutil.copyfile(str(file_path), str(local_in))
        print(
            f"[*] Local buffer ready: {local_in} | Codec: {codec_choice} | Res: {res_choice} | FPS: {fps_choice}"
        )

        vf_list = []
        if res_choice == "720p":
            vf_list.append("scale=-2:720")
        elif res_choice == "1080p":
            vf_list.append("scale=-2:1080")

        if fps_choice != "Source":
            vf_list.append(f"fps={fps_choice}")

        if codec_choice in ("prores_ks", "dnxhr_lb"):
            vf_list.append("format=yuv422p10le" if codec_choice == "prores_ks" else "format=yuv422p")
        else:
            vf_list.append("format=yuv420p")

        vf_str = ",".join(vf_list)

        if codec_choice == "hevc_amf":
            codec_args = ["-c:v", "hevc_amf", "-quality", "speed", "-b:v", "3500k", "-c:a", "aac", "-b:a", "128k"]
        elif codec_choice == "h264_amf":
            codec_args = ["-c:v", "h264_amf", "-quality", "speed", "-b:v", "5000k", "-c:a", "aac", "-b:a", "128k"]
        elif codec_choice == "prores_ks":
            codec_args = ["-c:v", "prores_ks", "-profile:v", "0", "-vendor", "apl0", "-c:a", "pcm_s16le"]
        elif codec_choice == "dnxhr_lb":
            codec_args = ["-c:v", "dnxhd", "-profile:v", "dnxhr_lb", "-c:a", "pcm_s16le"]
        else:
            codec_args = ["-c:v", "libx264", "-preset", "veryfast", "-crf", "22", "-c:a", "aac", "-b:a", "128k"]

        cmd = ["ffmpeg", "-y", "-i", str(local_in), "-vf", vf_str, *codec_args, str(local_out)]
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        success = res.returncode == 0

        if not success and codec_choice in ("hevc_amf", "h264_amf"):
            print(f"[!] {codec_choice} unavailable. Falling back to CPU libx264...")
            cmd_cpu = [
                "ffmpeg", "-y", "-i", str(local_in), "-vf", vf_str,
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "22",
                "-c:a", "aac", "-b:a", "128k", str(local_out),
            ]
            cpu = subprocess.run(cmd_cpu, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            success = cpu.returncode == 0
            if not success:
                err = cpu.stderr.decode("utf-8", errors="ignore")
                print("[ERROR] FFmpeg failed:\n" + err[-400:])
        elif not success:
            err = res.stderr.decode("utf-8", errors="ignore")
            print("[ERROR] FFmpeg failed:\n" + err[-400:])

        if success:
            shutil.copyfile(str(local_out), str(target_proxy))
            print(f"[OK] Proxy deployed: {target_proxy}")
            try:
                shutil.move(str(file_path), str(target_original))
                print(f"[OK] Source archived: {target_original}")
            except Exception as e:
                print(f"[!] Archive notice: {e}")
            send_windows_toast("Lanya Transcode Complete", f"{proxy_name} ({codec_choice} {res_choice}) ready.")
        else:
            send_windows_toast("Lanya Transcode Failed", f"Failed to transcode {file_path.name}.")
    except Exception as ex:
        print(f"[EXCEPTION] {ex}")
        send_windows_toast("Lanya Transcode Error", f"{file_path.name}: {ex}")
    finally:
        for tmp in (local_in, local_out):
            if tmp.exists():
                try:
                    os.remove(str(tmp))
                except Exception:
                    pass


def spawn_tray_card(
    file_path: Path,
    proxies_dir: Path,
    originals_dir: Path,
    default_codec: str,
    default_res: str,
    default_fps: str,
) -> None:
    root = tk.Tk()
    root.overrideredirect(True)
    root.attributes("-topmost", True)
    root.configure(bg="#18181b", highlightthickness=2, highlightbackground="#3f3f46")

    w, h_col, h_exp = 540, 165, 360
    sw = root.winfo_screenwidth()
    sh = root.winfo_screenheight()
    x = sw - w - 35
    y = sh - h_col - 85
    root.geometry(f"{w}x{h_col}+{x}+{y}")

    header = tk.Frame(root, bg="#18181b")
    header.pack(fill="x", padx=18, pady=(14, 6))
    tk.Label(header, text="Cloud Ingest", fg="#10b981", bg="#18181b", font=("Segoe UI", 12, "bold")).pack(side="left")

    countdown = [10]
    timer_lbl = tk.Label(header, text="Auto-run in 10s", fg="#a1a1aa", bg="#18181b", font=("Segoe UI", 10))
    timer_lbl.pack(side="right")

    disp_name = file_path.name if len(file_path.name) <= 42 else (file_path.name[:39] + "...")
    tk.Label(root, text=disp_name, fg="#f4f4f5", bg="#18181b", font=("Segoe UI", 11, "bold"), anchor="w").pack(fill="x", padx=18, pady=(2, 8))

    settings_box = tk.Frame(root, bg="#27272a")
    codec_var = tk.StringVar(value=default_codec)
    res_var = tk.StringVar(value=default_res)
    fps_var = tk.StringVar(value=default_fps)

    row0 = tk.Frame(settings_box, bg="#27272a")
    row0.pack(fill="x", padx=14, pady=5)
    tk.Label(row0, text="Codec:", fg="#d4d4d8", bg="#27272a", font=("Segoe UI", 10, "bold"), width=11, anchor="w").pack(side="left")
    for c_val, c_lbl in [("hevc_amf", "HEVC"), ("h264_amf", "H.264"), ("prores_ks", "ProRes"), ("dnxhr_lb", "DNxHR")]:
        tk.Radiobutton(row0, text=c_lbl, variable=codec_var, value=c_val, bg="#27272a", fg="#f4f4f5", selectcolor="#18181b", activebackground="#27272a", font=("Segoe UI", 10)).pack(side="left", padx=6)

    row1 = tk.Frame(settings_box, bg="#27272a")
    row1.pack(fill="x", padx=14, pady=5)
    tk.Label(row1, text="Resolution:", fg="#d4d4d8", bg="#27272a", font=("Segoe UI", 10, "bold"), width=11, anchor="w").pack(side="left")
    for r in ["720p", "1080p", "Source"]:
        tk.Radiobutton(row1, text=r, variable=res_var, value=r, bg="#27272a", fg="#f4f4f5", selectcolor="#18181b", activebackground="#27272a", font=("Segoe UI", 10)).pack(side="left", padx=8)

    row2 = tk.Frame(settings_box, bg="#27272a")
    row2.pack(fill="x", padx=14, pady=(5, 8))
    tk.Label(row2, text="Frame Rate:", fg="#d4d4d8", bg="#27272a", font=("Segoe UI", 10, "bold"), width=11, anchor="w").pack(side="left")
    for f in ["Source", "24", "30", "60"]:
        tk.Radiobutton(row2, text=f, variable=fps_var, value=f, bg="#27272a", fg="#f4f4f5", selectcolor="#18181b", activebackground="#27272a", font=("Segoe UI", 10)).pack(side="left", padx=8)

    btn_bar = tk.Frame(root, bg="#18181b")
    btn_bar.pack(fill="x", padx=18, pady=(4, 14))

    user_accepted = [False]
    params = {}
    timer_id = [None]

    def accept():
        if timer_id[0]:
            root.after_cancel(timer_id[0])
        params["codec"] = codec_var.get()
        params["res"] = res_var.get()
        params["fps"] = fps_var.get()
        user_accepted[0] = True
        root.destroy()

    def ignore():
        if timer_id[0]:
            root.after_cancel(timer_id[0])
        print(f"[*] Skipped: {file_path.name}")
        root.destroy()

    is_expanded = [False]

    def toggle_expand():
        if timer_id[0]:
            root.after_cancel(timer_id[0])
        timer_lbl.config(text="Auto-run paused")
        if not is_expanded[0]:
            settings_box.pack(fill="x", padx=18, pady=6, before=btn_bar)
            root.geometry(f"{w}x{h_exp}+{x}+{sh - h_exp - 75}")
            opt_btn.config(text="Hide Options ▲")
            is_expanded[0] = True
        else:
            settings_box.pack_forget()
            root.geometry(f"{w}x{h_col}+{x}+{y}")
            opt_btn.config(text="Options ▼")
            is_expanded[0] = False

    tk.Button(btn_bar, text="Transcode", bg="#2563eb", fg="#ffffff", activebackground="#1d4ed8", font=("Segoe UI", 10, "bold"), relief="flat", padx=14, pady=5, cursor="hand2", command=accept).pack(side="left")
    opt_btn = tk.Button(btn_bar, text="Options ▼", bg="#27272a", fg="#d4d4d8", activebackground="#3f3f46", font=("Segoe UI", 10), relief="flat", padx=12, pady=5, cursor="hand2", command=toggle_expand)
    opt_btn.pack(side="left", padx=10)
    tk.Button(btn_bar, text="✕ Dismiss", bg="#18181b", fg="#71717a", activebackground="#27272a", activeforeground="#ef4444", font=("Segoe UI", 10), relief="flat", padx=10, pady=5, cursor="hand2", command=ignore).pack(side="right")

    def tick():
        countdown[0] -= 1
        if countdown[0] <= 0:
            accept()
        else:
            timer_lbl.config(text=f"Auto-run in {countdown[0]}s")
            timer_id[0] = root.after(1000, tick)

    timer_id[0] = root.after(1000, tick)
    root.mainloop()

    if user_accepted[0]:
        run_transcode(file_path, proxies_dir, originals_dir, params["codec"], params["res"], params["fps"])


def scan_inbox(inbox_dir: Path, proxies_dir: Path, originals_dir: Path, codec: str, res: str, fps: str) -> None:
    if not inbox_dir.exists():
        return
    try:
        items = list(inbox_dir.iterdir())
    except Exception:
        return

    for item in items:
        if item.is_file() and item.suffix.lower() in VIDEO_EXTS:
            if item.name not in processed_files:
                try:
                    if item.stat().st_size == 0:
                        continue
                except Exception:
                    continue
                processed_files.add(item.name)
                print(f"\n[+] Incoming clip: {item.name}")
                spawn_tray_card(item, proxies_dir, originals_dir, codec, res, fps)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Lanya Interactive Transcode Worker")
    parser.add_argument("--inbox", default=os.environ.get("LANYA_INBOX_DIR", ""))
    parser.add_argument("--proxies", default=os.environ.get("LANYA_PROXIES_DIR", ""))
    parser.add_argument("--originals", default=os.environ.get("LANYA_ORIGINALS_DIR", ""))
    parser.add_argument("--codec", default=os.environ.get("LANYA_CODEC", "hevc_amf"))
    parser.add_argument("--res", default=os.environ.get("LANYA_RES", "720p"))
    parser.add_argument("--fps", default=os.environ.get("LANYA_FPS", "Source"))
    args = parser.parse_args()

    if args.inbox:
        inbox_dir = Path(args.inbox)
        base_dir = inbox_dir.parent
    else:
        p_z = Path(r"Z:\Media\_Inbox")
        base_dir = Path(r"Z:\Media") if p_z.exists() else Path(r"\\127.0.0.1@8080\DavWWWRoot\Media")
        inbox_dir = base_dir / "_Inbox"

    proxies_dir = Path(args.proxies) if args.proxies else (base_dir / "Proxies_720p")
    originals_dir = Path(args.originals) if args.originals else (base_dir / "Originals")

    print(f"[*-] Tray monitor active on: {inbox_dir} (preset={args.codec} {args.res} {args.fps})")
    while True:
        scan_inbox(inbox_dir, proxies_dir, originals_dir, args.codec, args.res, args.fps)
        time.sleep(3)
