# UMT Recorder

Windows için Rust ile yazılmış, çok hafif bir ekran kaydedici. **[English](README.md)**

Programı açın, ne kaydedeceğinizi seçin, Kaydet'e basın. Çözünürlüğü, FPS'i ve kaliteyi bilgisayarınıza göre kendisi ayarlar.

**[Kurulum programını indir](https://github.com/umutlab/UMTRecorder/releases/latest/download/UMTRecorder-Setup.exe)** · [Taşınabilir exe](https://github.com/umutlab/UMTRecorder/releases/latest/download/UMTRecorder.exe) · [Tüm sürümler](https://github.com/umutlab/UMTRecorder/releases)

Kurulum programı ve uygulama imzalı değildir; Windows ilk açılışta "bilinmeyen yayımcı" uyarısı gösterebilir.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/tr-dark.png">
  <img alt="UMT Recorder: ne kaydedileceğini seçme ekranı ve kaynak, ses, mikrofon ve Kaydet düğmesinin olduğu kayıt sayfası" src="assets/screenshots/tr-light.png">
</picture>

| | Oyun | Normal | Genel |
|---|---|---|---|
| Ne için | oyunlar | ders, tanıtım, toplantı | geri kalan her şey |
| Kaynak | oyunun ekranı | ana ekran | ana ekran |
| FPS | 60, güçlü sistemde 120'ye kadar | 30 | 60, zayıf sistemde 30 |
| Ses | sistem | sistem + mikrofon | sistem |
| İmleç | gizli | görünür | görünür |

Her modda başka bir ekranı, tek bir pencereyi veya fareyle çizdiğiniz bir bölgeyi de kaydedebilirsiniz.

## Özellikler

- Yalnızca sizin hesabınıza kurulur, yönetici izni istemez. Taşınabilir exe kurulmadan çalışır.
- MP4 (H.264 + AAC). Mümkünse sıkıştırmayı ekran kartı yapar.
- Tam renk: H.264 rengi yarı çözünürlükte saklar; simgeler ve küçük yazılar bu yüzden bulanıklaşır. Donanım kodlayıcısı varsa yaklaşık 1920×1080'e kadar ekranlar 60 FPS'e kadar iki kat boyutta (3840×2160) kaydedilir ve her piksel kendi rengini korur. 60 FPS'in üstünde veya daha büyük ekranlarda boyut aynı kalır, bir süzgeç bulanıklığı azaltır.
- Bilgisayar yetişemezse FPS'i kendisi düşürür.
- Boşluk bırakmadan duraklatıp devam eder. Mikrofon kayıt sırasında susturulabilir.
- Ctrl+Shift+F9 başlatır ve durdurur, Ctrl+Shift+F10 duraklatır.
- Eski kaydın üzerine asla yazmaz. Disk dolmaya yaklaşınca veya kaydedilen pencere kapanınca kaydı güvenle bitirir.
- Windows'un açık, koyu ve yüksek karşıtlık temasına ve metin boyutuna uyar. Her şey klavyeyle kullanılabilir ve ekran okuyucular için adlandırılmıştır.
- Türkçe ve İngilizce; Windows görüntü diline göre seçilir.

## Gizlilik

UMT Recorder'da ağ kodu yoktur, veri toplamaz ve göndermez. Kayıtlar `Videolar\UMTRecorder` klasörüne veya seçtiğiniz klasöre gider. Bunun dışında yalnızca ayarlarınızı tutan `%APPDATA%\UMTRecorder\config.txt` dosyasını yazar. Program kaldırılınca ikisi de silinmez. Mikrofon açıkken pencerede kırmızı bir uyarı görünür; kayıt başlarken ekrandaki bir not da bunu söyler. Bu not videoya girmez.

## Ne kadar hafif?

Yayın derlemesiyle Windows 11, 12 iş parçacıklı bir işlemci ve RTX 3050 üzerinde, 1920×1080 masaüstü her modda birkaç saniye kaydedilerek ölçüldü:

| | |
|---|---|
| Program boyutu | 514 KB |
| Bellek, boşta | 24 MB |
| Bellek, kayıtta | yaklaşık 110 MB |
| İşlemci, kayıtta | tüm işlemcinin yaklaşık %0,5 ile %2'si |

Masaüstü çoğunlukla hareketsizdi. Başka bilgisayarlarda sonuç değişir; donanım kodlayıcısı yoksa işlemci kullanımı çok daha yüksek olur.

## Gereksinimler

64 bit Windows 10 sürüm 2004 veya üstü ya da Windows 11. Windows 10'da kaydedilen alanın çevresinde sarı bir çerçeve görünebilir; bunu Windows çizer ve videoda yer almaz.

## Derleme

MSVC araçlarıyla [Rust](https://rustup.rs) kurun, ardından:

```
cargo build --release
```

Program `target\release\UMTRecorder.exe` dosyasıdır.

Kurulum programını derlemek için [Inno Setup](https://jrsoftware.org/isinfo.php) 6.6 veya üstünü kurun, ardından:

```
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" installer.iss
```

Sonuç `target\release\UMTRecorder-Setup.exe` dosyasıdır. Inno Setup yalnızca sizin hesabınıza kurulduysa `ISCC.exe`, `%LOCALAPPDATA%\Programs\Inno Setup 6` klasöründedir.

Motoru arayüz olmadan denemek için kısa bir kayıt yapıp dosyayı geri okuyabilirsiniz:

```
cargo run --release --example record -- general --seconds 5
```

## Bilinen sınırlar

- Kayıt sırasında elektrik kesilirse o dosya açılmaz, çünkü MP4 dosyası kayıt durunca tamamlanır.
- FAT32 diskler 4 GB'tan büyük dosya tutamaz; kayıt bu sınıra yaklaşınca biter.
- HDR ekranlar standart renklerle kaydedilir.
- Kopya korumalı bazı pencereler siyah görünür. Bunu Windows bilerek yapar.

## Lisans

[MIT](LICENSE)
