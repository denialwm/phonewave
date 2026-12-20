# qcom-qms-compat

在 Linux 上啟動 Xperia 1 V 原廠 QMS 的獨立使用者空間服務。唯一的目標組合為 XQ-DQ72、Sony 67.2.A.3.178、AArch64 小端序。本機手機上的測試紀錄見 [TEST.md](TEST.md)。

原廠 Android 的對照實驗中，在開機早期停用 vendor.qms 後，MPSS 約五分鐘便不再回覆新請求。這個專案讓原廠程式在 Linux 上自行處理 QMI 交換。程式不讀取或重播認證內容。它不需要 Phonewave 的原始碼，也不會啟動 Android framework、設定 APN、撥號或更改路由。

## 工作方式

1. 啟動器在主機 QRTR 網路等待節點 0 的服務 90，單次等候最多 90 秒。需由系統原有的數據機管理程式先啟動 MPSS。服務逾時會退出，systemd 限次重試。
2. 子程序使用獨立的掛載與 PID 命名空間、唯讀 proc、暫存 dev、run 及 data，以及兩個新的 binderfs 裝置。保留主機網路以存取 QRTR，不取用現有 Android Binder 裝置。
3. 兩個小型 Binder 管理器以 UID 1000 執行，只接受 UID 1001 的註冊與查詢。等到兩者都進入處理迴圈後，寫入私有 Bionic 屬性區，再以 Bionic 讀回就緒值。
4. 以 UID 1001 啟動本機 Sony qms。原廠 qms、linker 和 seccomp 政策保持原樣。為同時載入系統與 VNDK 的 Binder 介面，建置時只在本機副本調整 libbinder 及 libbinder_ndk 的 ELF 連結名稱和版本標籤。服務停止會銷毀暫存環境。

## 從本機映像建置

在 Linux 主機準備 Python 3、GNU make、debugfs、readelf、原生 C 編譯器、aarch64-linux-gnu-gcc、Arm64 glibc 靜態庫和 Linux UAPI 標頭。原始檔案需來自可信任、指定版本的手機。將解開的 raw ext4 映像 vendor_a.img、system_a.img、system_ext_a.img 放在同一目錄。請勿將映像或產物提交到 Git。

```sh
make IMAGES=/path/to/sony-stock test
make DESTDIR="$PWD/build/stage" install
```

Arm64 原生建置可用 CROSS_COMPILE=。若變更原廠輸入或提取腳本，先將舊的 build 目錄移至專案以外，再重新建置。提取工具從兩個 APEX 讀取 runtime 及 VNDK，核對相依庫、ELF 必要符號、檔案清單和每個檔案的 SHA-256。版本不合即停止。Git 倉庫只收錄程式、測試及校驗值。

## 目標系統

需要 Linux Binder IPC、binderfs、QRTR、procfs、tmpfs、PID 及掛載命名空間，並有系統服務負責 Qualcomm 韌體、RMTFS、TFTP、Sony 擴充服務及 MPSS 啟動。啟動器需要以 root 建立隔離環境。僅在可信任且 root 擁有的唯讀安裝目錄使用。目標機需要保留 Android 數字 UID/GID 的權限配置，請先核對 UID 1000、1001 和群組 1001、3010、1010、3003、3005 是否符合該系統的配置。這裡沒有使用使用者命名空間。

將 build/stage 內的 usr 目錄合併至目標系統根目錄，保留權限並由 root 擁有。在目標系統啟用服務。

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now qcom-qms-compat.service
sudo journalctl -b -u qcom-qms-compat.service
```

Denial 測試映像將同一份安裝目錄與 systemd 單元放到開機映像的模組目錄，對應地調整 ExecStart 路徑並加上 multi-user.target.wants 連結。Linux 核心及 DTB 保持 RC2 內容。若已使用該映像，不要再開第二個副本。

### 產生 Denial 的目錄覆蓋檔

完成上面的建置後，可另行匯出未壓縮目錄，用於組裝開機映像。

```sh
make tail OVERLAY="$PWD/build/overlay"
```

將新目錄內的內容合併到未封裝的 RELEASE 目錄，保持檔案模式及符號連結，封裝 EROFS 時設為 root 所有。工具不直接寫入手機，也不替換原有模組或 phone.conf。這一步只加入 QMS。數據機設備樹、Sony 擴充服務和 dmail 裝置設定須由手機移植專案另外提供。

## 驗證與停用

systemd 的 active 只能說明程序在執行。可用具備 AF_QIPCRTR 的 Python 3 在手機執行下列唯讀探測。每次均重新尋找 NAS 和 DMS，分別查詢 serving system 和 operating mode，只列出結果及延遲。建議以數據機實際啟動時間為準，在第 295、315、345、390 秒和更晚重測，同時核對期間沒有重新啟動。測試不會啟用行動數據。

```sh
sudo python3 -I -B tools/probe.py
```

要停用標準安裝的服務，可執行下列命令並重啟手機。若由映像內的連結啟用，需改用不含該連結的映像。停用後可能重現基帶失聯。

```sh
sudo systemctl disable --now qcom-qms-compat.service
```

本專案仍屬實驗性質。沒有包含原廠二進位檔、私有診斷服務、手機分區、使用者資料或可刷映像。
