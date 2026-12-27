<div align="center">

<img src="brand/logo/app-icon.svg" width="112" alt="Nafru Swale logosu">

<h1>Nafru Swale Database Management</h1>

Her değişikliği çalışmadan önce gösteren ve birçoğunu yedi gün içinde geri alabilen, veritabanlarınız için bir masaüstü uygulaması.

[Web sitesi](https://swale.nafru.com/) | [İndirme](https://github.com/0furkancolak/swale/releases/latest) | [Sponsor](https://github.com/sponsors/nafrucom)

[English](README.md) | Türkçe | [Deutsch](README.de.md)

[![Son sürüm](https://img.shields.io/github/v/release/0furkancolak/swale?label=s%C3%BCr%C3%BCm)](https://github.com/0furkancolak/swale/releases/latest)
[![CI durumu](https://github.com/0furkancolak/swale/actions/workflows/ci.yml/badge.svg)](https://github.com/0furkancolak/swale/actions/workflows/ci.yml)
[![Lisans: Apache-2.0](https://img.shields.io/badge/lisans-Apache--2.0-blue)](LICENSE)

</div>

![Nafru Swale penceresi: solda veritabanı ağacı, sağda orders tablosunun ödenmiş siparişleri](docs/swale.png)

## Canlı veritabanında tek bir yanlış komut

Birden çok veritabanı türüyle, her biri için ayrı bir araçla çalışırsınız ve açık pencerelerden biri canlı veritabanıdır. Unutulan bir `WHERE` veri kaybetmeye yeter.

Nafru Swale, PostgreSQL'i de Redis'i de aynı pencerede açar. Her değişiklik, çalışacak komutu ve satır sayısını gösteren bir onayı bekler. Canlı olarak işaretlenen ya da hiç işaretlenmeyen bağlantı salt okunur açılır. Birçok değişiklik yedi gün içinde geri alınabilir, alınamayacak olan çalışmadan önce onay penceresinde belirtilir. Rust ve [GPUI](https://gpui.rs) ile yazıldı.

## Özellikler

- **Yerel veritabanına tek tıkla giriş.** Bilgisayarınızda ve konteynerlerde çalışan veritabanlarını bulur. Konteynerin ayarlarındaki ya da kendi `~/.pgpass` ve `~/.my.cnf` dosyalarınızdaki bilgiyle girer, parola tahmin etmez.
- **Bütün sunucu tek ağaçta.** Her veritabanı, sütunlarına, indekslerine ve tabloyu oluşturan SQL'e kadar açılır.
- **Izgarada düzenleme.** Değişiklikler siz kaydedene kadar bekler, onay penceresi önce komutu ve satır sayısını gösterir.
- **Yedi gün geri alma.** PostgreSQL, MySQL ve SQLite'ta kaydedilen değişiklikler, silinen satırlar ve silinen tablolar. Kayıt saklanamayacak kadar büyükse komut çalışmadan önce iki kez uyarı çıkar.
- **Sorgular.** Öneriler, tek tek çalışan komutlar, geçmiş, kayıtlı sorgular, EXPLAIN ve CSV, JSON, Markdown, Excel olarak dışa aktarma.
- **Diyagramlar.** Tablolar ve ilişkileri, DBML ile tasarımlar ve tasarımı veritabanına taşıyan adımlar.
- **Her türe kendi görünümü.** Redis için anahtar ağacı, MongoDB ve Qdrant için belgeler.
- **SSH tünelleri.** Bilgisayarınızdaki `ssh` kullanılır, bu yüzden `~/.ssh/config`, agent ve ProxyCommand çalışmaya devam eder.
- **İsteğe bağlı yardımcı: Claude.** Kendi API anahtarınızla sorgu yazar, açıklar veya düzeltir. Satırları hiç görmez, yazdığı hiçbir şey kendiliğinden çalışmaz. Yerel bir MCP sunucusu yapıyı başka istemcilere sunabilir, varsayılan olarak kapalıdır.

Parolalar sistemin anahtarlığında durur ve okunabilir bir dosyaya hiç yazılmaz. Bütün kurallar ve Nafru Swale'in koruyamadığı durumlar [docs/SAFETY.md](docs/SAFETY.md) dosyasındadır (İngilizce).

## Veritabanları

| Satırlar düzenlenebilir | Alanlar düzenlenebilir | Yalnızca okuma |
| --- | --- | --- |
| PostgreSQL, MySQL, MariaDB, SQLite | MongoDB, Redis, Qdrant | ClickHouse, SQL Server |

CockroachDB, TimescaleDB, Supabase, Neon, PlanetScale, Valkey ve Dragonfly, uyumlu oldukları motor üzerinden bağlanır.

**Gerçek bir sunucu veya hesapla hiç denenmeyenler:** SQL Server, Supabase, Neon, PlanetScale, Cassandra, ScyllaDB, Elasticsearch ve OpenSearch.

## Kurulum

Kurulan uygulamanın adı kısaca "Swale" olarak görünür: Mac'te `Swale.app`, Windows'un Başlat menüsünde ve Linux masaüstünün menüsünde "Swale".

### macOS

[Homebrew](https://brew.sh) ile. Mac paketi Apple Silicon ve Intel işlemcide çalışır.

```sh
brew install --cask 0furkancolak/tap/swale
```

### Windows

[Scoop](https://scoop.sh) ile:

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install swale
```

### Kurulum dosyaları

[Son sürümün sayfasında](https://github.com/0furkancolak/swale/releases/latest) Mac için `.dmg`, Windows için `-setup.exe`, Debian ve Ubuntu için `.deb`, diğer Linux sistemleri için `.tar.gz` bulunur. Mac paketi imzalı ve Apple onaylıdır. Windows dosyası imzasızdır, bu yüzden Windows açılışta uyarır.

### Kaynaktan derleme

[Rust](https://rustup.rs), Mac'te ayrıca Xcode gerekir. Linux'un istediği paketler [ci.yml](.github/workflows/ci.yml) dosyasındadır.

```sh
git clone https://github.com/0furkancolak/swale
cd swale
cargo run --release
```

`SWALE_DATA_DIR=/some/folder` bir denemeyi gerçek bağlantılarınızdan ayrı tutar. Sürüm sayfasındaki dosyaları `packaging/package.sh` ve `packaging/installers.sh` üretir.

## Hızlı başlangıç

1. "Add connection" sayfası, bilgisayarınızda ve konteynerlerde çalışan veritabanlarını listeler. Tıklayınca giriş yapılır, parola eksikse form açılır.
2. Bağlantı Development, Staging veya Production olarak işaretlenir. İşaretsiz bağlantı canlı sayılır ve salt okunur açılır. Adını yazmak, yazma iznini 15 dakikalığına açar.
3. Ağaçtan bir tablo seçip hücreye yazarak değeri değiştirebilirsiniz. Bu aşamada veritabanına bir şey yazılmaz.
4. Kaydedince onay penceresi açılır. Komutu ve etkileyeceği satırları gösterir, yalnızca siz onaylayabilirsiniz.
5. Changes sayfası çalışanları listeler ve mümkün olanları geri alır.

| Tuş | İş |
| --- | --- |
| `⌘K` | Tablo, bağlantı ve sayfalarda hızlı arama |
| `⌘⇧N` | Yeni bağlantı |
| `⌘T` | Yeni sorgu |
| `⌘Enter` | Komutu veya seçimi çalıştırır. Veri değiştiren komut önce onayı açar |
| `⌘F` | Tablonun satırlarını süzer |
| `⌘S` | Tablodaki değişikliklerinizin onayını açar |
| `F1` | Bütün tuşları listeler |

Windows ve Linux'ta ⌘ yerine Ctrl kullanılır. Enter hiçbir değişikliği onaylamaz.

## Sınırlar

Veritabanını değiştirebilen her araçta olduğu gibi **önemli verilerin yedeği bulunmalıdır**. **Nafru Swale'i Windows'ta veya Linux'ta henüz kimse elle kullanmadı.**

| Sistem | Ne denendi |
| --- | --- |
| Mac, Apple Silicon | macOS 27'de elle kullanıldı. Pencere GitHub'daki macOS 15'te de açılıyor |
| Mac, Intel | Pencere macOS 15'te Rosetta ile açılıyor. Gerçek bir Intel Mac'te hiç denenmedi |
| Windows, 64 bit | GitHub'daki Windows Server 2022'de kurulum çalışıyor, pencere açılıyor ve testler geçiyor |
| Linux, 64 bit | GitHub'daki Ubuntu 22.04'te `.deb` kuruluyor, pencere X11 ve Wayland'de açılıyor ve testler geçiyor |

- Canlı veritabanı için en güçlü koruma, yazma yetkisi olmayan bir veritabanı kullanıcısıdır. Denetim, komutun metnini okur ve sunucudaki bir fonksiyonun yaptığı her şeyi göremez.
- SQL Server, MongoDB, Cassandra ve ScyllaDB'de salt okunur oturum yoktur. Onlarda ve Redis, Qdrant, Elasticsearch, OpenSearch bağlantılarında kullanıcının yetkileri dışındaki tek koruma izin verilen komutların listesidir.
- Windows ve Linux'ta sistem, kayıtlı parolayı aynı kişinin bütün programlarına sormadan verir.
- Geri alma PostgreSQL, MySQL ve SQLite içindir. Bir tetikleyicinin başka yerde yaptığı değişiklik geri gelmez.
- Windows'ta yedekleme, geri yükleme ve silinen bazı nesneleri geri alma yoktur.
- Mac uygulaması macOS 11 ve sonrası için derlenir, ama macOS 15'ten eskisi denenmedi.
- Windows'ta tüneller, yardımcı ve gerçek pencerede tıklayıp yazmak hiç denenmedi.

Devamı [docs/SAFETY.md](docs/SAFETY.md), [docs/WINDOWS.md](docs/WINDOWS.md) ve [docs/LINUX.md](docs/LINUX.md) dosyalarındadır (İngilizce).

## Belgeler

Bu belgeler İngilizcedir:

- [Güvenlik](docs/SAFETY.md) ve [geri alma](docs/UNDO.md): veriyi kim değiştirebilir, ne kadar süre ne saklanır
- [Klavye kısayolları](docs/SHORTCUTS.md)
- Bilgisayarınızdaki [veritabanları nasıl bulunur](docs/DISCOVERY.md)
- [Windows](docs/WINDOWS.md) ve [Linux](docs/LINUX.md): orada farklı olanlar ve eksikler
- [Değişiklikler](CHANGELOG.md)

## Katkı

Hatalar ve öneriler için [issue sayfasını](https://github.com/0furkancolak/swale/issues) kullanabilirsiniz. Testleri `cargo test --features driver` çalıştırır. [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) neyin nerede olduğunu gösterir (İngilizce). Güvenlik sorunları herkese açık issue olarak yazılmamalıdır. Özel bildirimin yolu [SECURITY.md](SECURITY.md) dosyasındadır.

## Destek

Nafru Swale işinize yarıyorsa [GitHub Sponsors](https://github.com/sponsors/nafrucom) üzerinden destek olabilirsiniz. Destek olsanız da olmasanız da bütün özellikler ücretsiz kalır. Diğer konular için [Nafru iletişim sayfasını](https://nafru.com/tr/iletisim) kullanabilirsiniz.

## Lisans

[Apache-2.0](LICENSE). Programın içindeki yazılımların lisansları [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) dosyasındadır. 0.2.0'dan önceki sürümler MIT lisansıyla yayımlandı. Outfit ve Geist Mono yazı tipleri SIL Open Font License ile lisanslıdır. Veritabanı logoları sahiplerinin markalarıdır ve yalnızca bağlantının hangi veritabanına ait olduğunu gösterir.
