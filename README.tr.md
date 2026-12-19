<div align="center">

<img src="docs/images/banner.svg" alt="dmap — ultra hızlı yerel disk alanı analizcisi" width="100%">

[English](README.md) · **Türkçe**

[![Rust](https://img.shields.io/badge/Rust-2024_edition-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows_%7C_çapraz_platform-0078D6?logo=windows&logoColor=white)](#-kurulum)
[![GUI](https://img.shields.io/badge/GUI-egui-4f46e5)](https://github.com/emilk/egui)
[![Lisans](https://img.shields.io/badge/lisans-MIT%20%2F%20Apache--2.0-blue)](#-lisans)

**Diskini neyin doldurduğunu dakikalar değil, saniyeler içinde gör.**

dmap, NTFS Ana Dosya Tablosu'nu (`$MFT`) doğrudan okuyarak çok hızlı tarar; sonucu
etkileşimli bir yastık (cushion) treemap, klasör ağacı ve dosya türü dağılımı olarak gösterir.

</div>

---

## ✨ Öne çıkanlar

<table>
<tr>
<td width="50%" valign="top">

### ⚡ Çok hızlı tarama
Klasörleri tek tek dolaşmak yerine NTFS **`$MFT`**'yi doğrudan okur.
**`C:\` üzerindeki 2,5 milyon dosya ~5,5 saniyede** — normal taramaya göre **36 kata kadar hızlı**.

</td>
<td width="50%" valign="top">

### 🗺️ Cushion treemap
Her dosya, kapladığı alan kadar büyük, gölgeli bir dikdörtgendir.
Büyük dosyalar hemen göze çarpar. Tıkla bul, çift tıkla içine gir.

</td>
</tr>
<tr>
<td valign="top">

### 🪶 Az bellek kullanımı
Dosya başına yaklaşık **84 bayt**. 1 milyon dosya ≈ 80 MiB RAM,
5 milyon dosya ≈ 400 MiB.

</td>
<td valign="top">

### 🧹 Güvenli temizlik
Geri Dönüşüm Kutusu'na gönder ya da kalıcı sil. Kritik sistem
yollarının silinmesi engellenir.

</td>
</tr>
<tr>
<td valign="top">

### 🔍 Güçlü arama
Metin, glob (`*.log`) veya regex ile ara; boyut, uzantı,
dosya/klasör türü ve tarihe göre filtrele.

</td>
<td valign="top">

### 📸 Anlık görüntü ve karşılaştırma
Taramayı sıkıştırılmış `.dmap` dosyası olarak kaydet, iki kaydı karşılaştır;
neyin büyüdüğünü (`+GB`) ve küçüldüğünü (`-GB`) gör.

</td>
</tr>
</table>

## 💽 Desteklenen dosya sistemleri ve platformlar

| Dosya sistemi | Windows | Linux | Motor |
|---|---|---|---|
| NTFS | ✅ | ✅ (`ntfs3`, `ntfs-3g`) | Windows'ta Yönetici olarak `$MFT`, aksi halde paralel tarayıcı |
| exFAT · FAT32 · FAT12/16 | ✅ | ✅ (`exfat`, `vfat`) | Paralel tarayıcı (FAT'ta hard link olmadığından bu kontrol atlanır) |
| ReFS · UDF · CDFS | ✅ | ✅ (`udf`, `iso9660`) | Paralel tarayıcı |
| ext2/3/4 · Btrfs · XFS · F2FS · ZFS | — | ✅ | Paralel tarayıcı |
| SMB/CIFS · NFS paylaşımları | ✅ | ✅ | Paralel tarayıcı (daha az iş parçacığı) |

Linux'ta bağlama noktaları `/proc/self/mountinfo` üzerinden okunur; etiketler ve `fuseblk`
birimlerinin (ntfs-3g, exfat-fuse) gerçek türü udev'den alınır, USB/SD kartlar *Removable*
olarak gösterilir. Windows'taki gibi (bağlı klasörler hiçbir zaman takip edilmez) tarama tek
bir dosya sisteminde kalır: hedefin altındaki diğer bağlama noktaları ve çekirdek sahte dosya
sistemleri (`/proc`, `/sys`, `/dev`) atlanır. Diğer bağlı dosya sistemlerine de inmek için
`--cross-mounts` kullanın.

## 🖼️ Ekran görüntüsü

<div align="center">
<img src="docs/images/screenshot.png" alt="dmap ana penceresi: klasör ağacı, uzantı listesi ve cushion treemap" width="100%">
<sub>Klasör ağacı (sol) · boyuta göre uzantılar (sağ) · cushion treemap (alt)</sub>
</div>

## 📦 Kurulum

### İndirme

Son sürümü [Releases sayfasından](https://github.com/TheRaven815/dmap/releases/latest) indirin:

| Dosya | Nedir |
|---|---|
| `dmap-<sürüm>-x64-setup.exe` | Kurulum dosyası (Başlat menüsü, isteğe bağlı Gezgin sağ tık menüsü ve PATH) |
| `dmap-<sürüm>-x86_64-pc-windows-msvc-portable.zip` | Kurulum gerektirmeyen taşınabilir ZIP |
| `SHA256SUMS.txt` | Yukarıdaki dosyaların özetleri |

Masaüstü uygulaması açılışta GitHub'da yeni sürüm olup olmadığına bakar ve varsa bir bildirim
şeridi gösterir. Kurulumla yüklenmiş sürümde **İndir** kurulum dosyasını arka planda indirip
SHA-256 özetini doğrular; ardından **Güncelle ve yeniden başlat** güncellemeyi sessizce kurar ve
dmap'i yeniden açar. Taşınabilir ZIP sürümünde bunun yerine sürüm sayfası açılır. Denetimi
**Ayarlar → Sistem** altından kapatabilir ya da elle başlatabilirsiniz.
Komut satırından: `dmap-cli update`.

### Kaynaktan derleme

[Rust](https://rustup.rs/) **1.95 veya üstü** gerekir.

```powershell
git clone https://github.com/TheRaven815/dmap.git
cd dmap
cargo build --release
```

Programlar `target\release\` klasörüne çıkar:

| Dosya | Ne işe yarar |
|---|---|
| `dmap-gui.exe` | Masaüstü uygulaması |
| `dmap-cli.exe` | Betikler ve otomasyon için komut satırı aracı |

### Taşınabilir ZIP / kurulum dosyası

```powershell
# dist\ klasörüne taşınabilir ZIP + SHA-256 özetleri (sürüm Cargo.toml'dan alınır)
.\packaging\build-portable.ps1
```

Ayrıca bir [Inno Setup](https://jrsoftware.org/isinfo.php) betiği (`packaging/dmap.iss`) ve
winget manifesti (`packaging/winget/`) de bulunur.

## 🚀 Hızlı başlangıç

### Masaüstü uygulaması

```powershell
cargo run --release -p dmap-gui
```

1. Açılır listeden bir sürücü seç ya da **Klasör Seç**'e tıkla.
2. **Tara**'ya bas veya **F5**'e bas.
3. Ağaçta gezin, treemap'teki dikdörtgenlere tıkla ya da sağdaki uzantı listesine bak.

> [!TIP]
> Hızlı NTFS `$MFT` motorunu kullanmak için dmap'i **Yönetici olarak** çalıştır.
> Standart kullanıcıyla paralel klasör taramasına geçer; sarı uyarı çubuğundaki
> butonla tek tıkla yönetici olarak yeniden başlatabilirsin.

Başlatma seçenekleri:

```powershell
dmap-gui.exe --scan D:\               # açılır açılmaz taramaya başla
dmap-gui.exe --open yedek.dmap        # kayıtlı bir anlık görüntüyü aç
dmap-gui.exe --engine fallback        # motoru zorla: auto | mft | fallback
```

### Komut satırı

```powershell
# Sürücüleri ve hızlı $MFT motorunun kullanılıp kullanılamayacağını listele
dmap-cli volumes

# Bir klasörü tara ve en büyük öğeleri göster
dmap-cli scan C:\Projeler --exclude node_modules --exclude target

# Anlık görüntü kaydet ve JSON olarak dışa aktar
dmap-cli scan C:\ --save-snapshot once.dmap --format json --output rapor.json

# İki kaydı karşılaştır; büyüme 5 GB veya fazlaysa çıkış kodu 10
dmap-cli diff once.dmap sonra.dmap --warn-growth 5GB
```

<details>
<summary><b>Tüm CLI komutları ve seçenekleri</b></summary>

| Komut | Açıklama |
|---|---|
| `volumes` | Bağlı sürücüleri, dosya sistemlerini ve `$MFT` uygunluğunu listeler |
| `scan <YOL>` | Bir sürücüyü veya klasörü tarar |
| `inspect <DOSYA.dmap>` | Kayıtlı bir anlık görüntüyü gösterir veya dışa aktarır |
| `diff <ÖNCE.dmap> <SONRA.dmap>` | İki anlık görüntüyü karşılaştırır |

| Seçenek | Açıklama |
|---|---|
| `--engine <auto\|mft\|fallback>` | Tarama motoru (varsayılan: `auto`) |
| `--format <table\|csv\|json>` | Çıktı biçimi (varsayılan: `table`) |
| `--output <DOSYA>` | Terminal yerine dosyaya yaz |
| `--exclude <DESEN>` | Klasör, dosya, glob veya yolu atla (tekrarlanabilir) |
| `--files` | Üst klasörler yerine en büyük dosyaları göster |
| `--top <N>` | Satır sayısı (varsayılan: 20) |
| `--depth <N>` | CSV/JSON dışa aktarımında en fazla klasör derinliği |
| `--logical` | Diskteki boyut yerine mantıksal boyutu kullan |
| `--unit <iec\|si\|win>` | Boyut birimi: IEC 1024 (varsayılan), SI 1000, Windows 1024 |
| `--save-snapshot <DOSYA.dmap>` | Taramadan sonra sıkıştırılmış anlık görüntü kaydet |
| `--space-nodes` | `[Free Space]` ve `[Unknown / Reserved]` öğelerini ekle |
| `--cross-mounts` | Linux: hedefin altına bağlı diğer dosya sistemlerine de in |
| `--threads <N>` | İş parçacığı sayısı |
| `--no-hardlink-dedup` | Hard link'leri birden fazla say (yedek motor) |
| `--include-files` | `diff`: dosya düzeyindeki değişiklikleri de listele |
| `--min-delta <BOYUT>` | `diff`: bundan küçük değişiklikleri yok say |
| `--max-depth <N>` | `diff`: klasör derinliğini sınırla |
| `--warn-size` / `--crit-size <BOYUT>` | Taranan toplam bu boyuta ulaşınca uyar |
| `--warn-used-pct` / `--crit-used-pct <YÜZDE>` | Sürücü bu oranda doluysa uyar |
| `--warn-growth` / `--crit-growth <BOYUT>` | `diff`: net büyüme bu boyuta ulaşınca uyar |
| `--quiet` | Özet başlığını gösterme (betikler için) |
| `--no-color` | ANSI renklerini kapat |

**Çıkış kodları:** `0` OK · `1` hata · `2` kullanım hatası · `10` UYARI · `11` KRİTİK
— izleme ve zamanlanmış görevler için kullanışlı.

</details>

## ⌨️ Klavye kısayolları

| Tuş | İşlem |
|---|---|
| <kbd>F5</kbd> | Tara / yenile |
| <kbd>Ctrl</kbd> + <kbd>F</kbd> | Aramaya odaklan |
| <kbd>Ctrl</kbd> + <kbd>,</kbd> | Ayarlar |
| <kbd>↑</kbd> <kbd>↓</kbd> <kbd>PgUp</kbd> <kbd>PgDn</kbd> <kbd>Home</kbd> <kbd>End</kbd> | Ağaçta gezin |
| <kbd>←</kbd> <kbd>→</kbd> / <kbd>Enter</kbd> | Klasörü daralt / genişlet |
| <kbd>Shift</kbd> + <kbd>Enter</kbd> · çift tık | Klasörün içine gir (yakınlaştır) |
| <kbd>Backspace</kbd> | Bir üst klasöre çık |
| <kbd>Delete</kbd> | Geri Dönüşüm Kutusu'na gönder |
| <kbd>Shift</kbd> + <kbd>Delete</kbd> | Kalıcı olarak sil |
| <kbd>Ctrl</kbd> + <kbd>C</kbd> | Yolu kopyala |
| <kbd>Ctrl</kbd> + <kbd>R</kbd> | Sadece seçili klasörü yeniden tara |
| <kbd>Alt</kbd> + <kbd>Enter</kbd> | Dosya özellikleri (Windows Gezgini / Linux dosya yöneticisi) |
| <kbd>Esc</kbd> | Pencereyi kapat |

## 📊 Performans

Windows'ta release derlemesiyle ölçülmüştür. Ayrıntılar: [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

| Sürücü | Dosya + klasör | NTFS `$MFT` | Normal tarama | Hızlanma |
|---|---:|---:|---:|---:|
| `C:\` (476 GiB) | 2.550.833 | **5,52 sn** | 64,85 sn | **11,7×** |
| `D:\` (932 GiB) | 137.123 | **1,29 sn** | 46,92 sn | **36,5×** |

| Ölçüm | Sonuç |
|---|---:|
| `$MFT` kayıt ayrıştırma | **~5 GiB/sn** |
| Treemap yerleşim + gölgelendirme, 100 bin öğe, 1280×720 | **17 ms** (~58 fps) |
| Dosya başına bellek | **84 bayt** |

## 🏗️ Mimari

```mermaid
flowchart LR
    subgraph scan["dmap-scanner"]
        MFT["NTFS $MFT okuyucu"]
        FB["Paralel klasör tarayıcı"]
    end
    CORE["dmap-core<br/>ağaç · arama · anlık görüntü · dışa aktarma"]
    TM["dmap-treemap<br/>squarified yerleşim · cushion gölge"]
    GUI["dmap-gui<br/>egui masaüstü uygulaması"]
    CLI["dmap-cli<br/>komut satırı"]

    MFT --> CORE
    FB --> CORE
    CORE --> TM
    CORE --> CLI
    TM --> GUI
    CORE --> GUI
```

| Crate | Görevi |
|---|---|
| [`dmap-core`](crates/dmap-core) | Kompakt bellek içi ağaç, boyut toplamları, arama, `.dmap` kayıtları, CSV/JSON dışa aktarma, karşılaştırma |
| [`dmap-scanner`](crates/dmap-scanner) | NTFS `$MFT` okuyucu ve çapraz platform paralel tarayıcı (hard link tekilleştirme ile) |
| [`dmap-treemap`](crates/dmap-treemap) | Squarified treemap yerleşimi, cushion gölgelendirme, renk paletleri (renk körü dostu Okabe-Ito dahil) |
| [`dmap-gui`](crates/dmap-gui) | Masaüstü uygulaması: ağaç, treemap, uzantı paneli, arama, dosya işlemleri, ayarlar |
| [`dmap-cli`](crates/dmap-cli) | Tarama, dışa aktarma, anlık görüntü ve izleme için komut satırı aracı |

## 🛠️ Geliştirme

```powershell
cargo test --workspace                                  # tüm testler
cargo clippy --workspace --all-targets -- -D warnings   # sıkı lint kontrolü
cargo bench --workspace                                 # Criterion ölçümleri
cargo run --release -p dmap-core --example mem_profile  # bellek profili
```

### Sürüm yayınlama

Sürümler GitHub Actions ile derlenir ([`.github/workflows/release.yml`](.github/workflows/release.yml)).
Kök `Cargo.toml` içindeki `version` değerini artırın, commit'leyin ve bir tag gönderin:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

Workflow testleri çalıştırır, Windows üzerinde taşınabilir ZIP'i ve kurulum dosyasını
derler, bunları `SHA256SUMS.txt` ile birlikte GitHub Release olarak yayınlar. `v0.2.0-beta.1`
gibi son ekli tag'ler ön sürüm (pre-release) olur ve uygulama içi güncelleme denetimi bunları
dikkate almaz. Tag ile `Cargo.toml` uyuşmazsa derleme tag'deki sürümü kullanır ve uyarı verir.

## 📄 Lisans

İsteğe bağlı olarak [MIT](LICENSE-MIT) veya [Apache-2.0](LICENSE-APACHE) lisansı altında dağıtılır.

---

<p align="center">Geliştirici: <a href="https://github.com/TheRaven815"><b>RavenCorp</b></a></p>
