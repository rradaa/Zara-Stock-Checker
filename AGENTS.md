# Zara Stock Checker — Proje Kuralları

## Tasarım Kalitesi (Anti-AI-Slop)
- Arayüz tasarımlarında sade, modern ve editoryal bir masaüstü dili kullan: dengeli boşluk, ince `1px` çerçeveler, projeye uygun sınırlı bir renk paleti ve sayılarda `tabular-nums`.
- Gereksiz neon gradyanlar, kalabalık KPI kutuları, aşırı efekt veya emoji yığınlarından kaçın.
- Üst çubukta veya kartlarda parlayan yeşil **"Takip Ediliyor" / "Live" / "Active" / "Online"** tarzı AI-slop durum rozetleri ve yanıp sönen nokta efektleri kullanma; gerekli durum bilgisini sade, düşük kontrastlı düz metin olarak göster.
- Arayüz tasarımı ve revizyonlarında Stitch kullan; Stitch CLI kuruluysa CLI ile, değilse `StitchMCP` araçlarıyla devam et.

## GitHub Yayın ve Açık Kaynak Hijyeni
- Repoda gerçek Zara logosu, sabit örnek/kişisel ürün veya kişisel test verisi (ör. özel `ntfy` konu adları, webhook URL'leri) bulundurma.
- `.gitignore`, MIT `LICENSE`, resmi olmayan/yasal uyarı metni ve geliştiricinin makinesine bağımlı olmayan dinamik build yapılandırması (`build.rs` içinde otomatik `rc.exe` tespiti) korunsun.
- Her zaman canlı veriyi (siteden çekilen ürün görselleri, renk, bölgesel fiyat ve bedenler) göster; veri yokken veya yüklenirken sabit bir ürün yerine nötr placeholder kullan.

## Dil ve Kullanıcı Deneyimi
- Uygulama Windows sistem dilini otomatik algılar (Türkçeyse `tr`, değilse `en`) ve arayüzde anında değiştirilebilir `TR | EN` seçeneği sunar.
- Görsel işleme (arkaplan temizleme vb.) veya UI iyileştirmelerini ekran görüntüsü alarak bizzat kontrol etmeden "kusursuz/tamamlandı" diye sunma.
- Yeni bir özellik eklenirken benzer açık kaynak Zara stok takip uygulamalarının yaygın hatalarını (sabit aralıkla bloklanma, gereksiz tekrar istek, bağlantı hatasını stok yok sanma) dikkate al.

## İletişim Tarzı
- Teknik bir araç veya derleme detayı (ör. `rc.exe`, Windows SDK, LTO) kullanıldığında jargonla geçiştirme; hem mantıklı çözümü uygula hem de ne işe yaradığını sade bir dille kısaca açıkla.
