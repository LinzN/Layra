# Layra Handbuch

Layra erfasst deine 3D-Drucke automatisch, führt dein Filamentlager, rechnet die Kosten jedes Drucks aus und schreibt aus Aufträgen fertige Angebote und Rechnungen als PDF. Dieses Handbuch erklärt alle Bereiche der Oberfläche der Reihe nach. Du findest es in Layra auch jederzeit unter **Hilfe**.

## Überblick

Die Oberfläche hat diese Bereiche (oben in der Leiste):

| Bereich | Wofür |
| --- | --- |
| Übersicht | Umsatz, Kosten und Gewinn im Monat oder Jahr, aktueller Lagerwert |
| Drucker | was gerade zu tun ist, Drucker live, geladene Spulen, Kennzahlen des Monats |
| Lager | Spulen anlegen, Restmengen sehen, nachwiegen |
| Inventar | fertig gedruckte Teile auf Lager, Wert, Verlauf |
| Drucke | alle erfassten und von Hand eingetragenen Drucke mit Kosten |
| Modelle | deine STL- und 3MF-Dateien (Modell-Bibliothek), verknüpft mit Drucken, Artikeln und Aufträgen |
| Aufträge | Kundenaufträge, Shop-Anfragen und Bestellungen mit Ablauf, Positionen, Dateien, Angebot und Rechnung |
| Postfach | E-Mails, die hereinkommen (nur wenn das Postfach eingerichtet ist) |
| Rechnungen | alle Rechnungen, Zahlungseingang, Storno, CSV-Export |
| Artikel | feste Produkte und Leistungen mit Preis (Shop, Versand …) |
| Kalkulator | Preis für einen geplanten Druck ausrechnen |
| Einstellungen | Kosten, Firma & Rechnung, E-Mail, Automatik, Shop-Anbindung, Drucker, Strommessgeräte, Materialien |
| Hilfe | dieses Handbuch |

Hast du in einem Auftrag oder in den Einstellungen etwas geändert und noch nicht gespeichert, fragt Layra nach, bevor du die Seite verlässt: **Speichern**, **Verwerfen** oder **Zurück** zur Seite.

**Auf Handy und Tablet** sind die Bereiche hinter dem Knopf mit dem Namen der aktuellen Seite und ☰ oben rechts. Tabellen werden auf dem Handy zu Karten: eine Karte pro Zeile, die Spaltennamen stehen links.

### Systemstatus

Rechts oben in der Leiste steht die Statusanzeige. Ihr Punkt fasst alles zusammen: grün mit „alles in Ordnung“ (dahinter je ein kleiner Punkt pro System), gelb mit dem Hinweis, rot mit der Störung, zum Beispiel „MQTT: getrennt“. Nicht eingerichtete Systeme (grau) zählen nicht. Ein Klick klappt die Liste aller Systeme auf:

| System | Grün | Gelb | Rot | Grau |
| --- | --- | --- | --- | --- |
| **MQTT** | Verbindung zum MQTT-Broker steht, Druckerdaten kommen an | – | Broker nicht erreichbar | – |
| **Shop** | Shop ist erreichbar (Layra fragt jede Minute `health.php` ab) | Shop läuft, erreicht aber Layra nicht, sein eBay-Abgleich hängt oder er arbeitet mit einem anderen eBay als Layra (Sandbox oder Live) | Shop nicht erreichbar | keine Shop-Adresse eingetragen |
| **Backup** | letztes Backup ist aktuell | automatische Backups aus, noch keins gemacht, das letzte ist zu alt oder die Kopie außer Haus ging nicht | letztes Backup fehlgeschlagen | – |
| **eBay** | Konto verbunden, Freigabe gültig | Freigabe läuft in weniger als 30 Tagen ab oder der letzte Abgleich ist fehlgeschlagen | nicht verbunden, Freigabe abgelaufen oder von eBay abgelehnt | eBay nicht eingerichtet |
| **Etsy** | Shop verbunden | der letzte Abgleich ist fehlgeschlagen | nicht verbunden oder Freigabe von Etsy abgelehnt | Etsy nicht eingerichtet |

Ein Klick auf ein System oder **Details** öffnet die Details (oben steht auch, welche Datenbank Layra nutzt): seit wann, welche Adresse, was eBay meldet, wann der Shop sich zuletzt bei Layra gemeldet hat. **Erneut prüfen** fragt Shop und eBay sofort neu ab. Ist Layra selbst nicht erreichbar (Dienst aus, Netzwerk weg), steht dort rot **Layra nicht erreichbar**. Unten auf der Seite erscheint dann „Layra antwortet nicht“ mit der Uhrzeit, von der die angezeigten Daten sind. Sobald Layra wieder antwortet, verschwindet der Hinweis von selbst.

**Erneut prüfen** gibt es auch direkt in der aufgeklappten Liste. Auf schmalen Bildschirmen zeigt die Anzeige nur den Punkt, die Liste klappt genauso auf. Ein Klick daneben oder Esc schließt sie.

Der typische Weg ist: Spulen ins **Lager**, Drucker drucken (Layra bucht automatisch ab), Drucke in einen **Auftrag** übernehmen, **Rechnung** erstellen, Zahlungseingang markieren.

## Erste Schritte

### Installation

Auf einem Debian- oder Ubuntu-Server installierst du Layra aus dem MirraNET-APT-Repository:

```
sudo install -d /etc/apt/keyrings
sudo curl -fsSL https://apt.mirranet.de/mirranet.gpg -o /etc/apt/keyrings/mirranet.gpg
echo "deb [signed-by=/etc/apt/keyrings/mirranet.gpg] https://apt.mirranet.de stable main" | sudo tee /etc/apt/sources.list.d/mirranet.list
sudo apt update && sudo apt install layra
```

Danach trägst du in `/etc/layra/config.yml` deinen MQTT-Broker ein (dort, wo snapmaker2mqtt und eufymake2mqtt hinsenden) und startest den Dienst neu:

```
sudo nano /etc/layra/config.yml
sudo systemctl restart layra
```

Das Paket installiert PostgreSQL gleich mit und legt dafür die Datenbank `layra` mit dem gleichnamigen Benutzer an. Ein Passwort brauchst du dafür nicht, Layra meldet sich über den lokalen Zugang an. Hattest du Layra vorher schon (mit der eingebauten SQLite-Datenbank), übernimmt Layra beim ersten Start nach dem Update alle Daten nach PostgreSQL. Die alte Datei bleibt als `/var/lib/layra/layra.db.imported` liegen.

Die Oberfläche erreichst du unter `http://<server>:8090`. Beim ersten Aufruf legst du dein **Admin-Konto** an (Benutzername und Passwort, mindestens 8 Zeichen). Danach meldest du dich damit an.

### Anmeldung

- Layra hat eine eigene Anmeldeseite. Die Anmeldung bleibt 30 Tage gespeichert, solange du Layra benutzt. Rechts oben steht, wer angemeldet ist, daneben **Abmelden**.
- Weitere Benutzer legst du unter **Einstellungen → Benutzer** an. Dort ändert auch jeder sein Passwort. Nach einer Passwortänderung ist der Benutzer auf allen anderen Geräten abgemeldet.
- **Zwei-Faktor-Anmeldung**: Nach dem Passwort fragt Layra nach einem Code aus einer App auf deinem Handy. Du schaltest sie unter **Einstellungen → Benutzer** ein (siehe dort). Von außerhalb deines eigenen Netzes geht die Anmeldung nur damit.
- **Passwort noch einmal**: Bevor sich Zugänge ändern oder alle Daten auf einmal bewegt werden, fragt Layra noch einmal nach deinem Passwort (mit Zwei-Faktor-Anmeldung auch nach einem Code). Das betrifft Benutzer, Passwörter und neue API-Tokens, das Herunterladen, Einspielen und Löschen von Backups, das Zurücksetzen der Daten und einen neuen Mailserver oder WebDAV-Ordner. Danach fragt Layra 15 Minuten lang nicht wieder. So kann niemand an einem offenen Browser alles mitnehmen oder löschen.
- Nach 5 falschen Passwörtern ist der Name für 15 Minuten gesperrt, aber nur für die Adresse, von der die Versuche kamen. Wer von außen Passwörter ausprobiert, sperrt dich also nicht aus. Nach 20 Fehlversuchen mit verschiedenen Namen ist die ganze Adresse gesperrt. Jede Anmeldung und jeder Fehlversuch steht mit Adresse im Log (`journalctl -u layra`).
- **Passwort vergessen?** Auf dem Server: `echo 'neues-passwort' | sudo -u layra layra --config /etc/layra/config.yml --set-password niklas`. Gibt es den Namen nicht, wird der Benutzer angelegt.
- **Neue Einstellungen nach Updates**: Bringt ein Update neue Einträge für die config.yml mit, trägt das Paket sie beim Update selbst mit ihren Standardwerten ein. Deine Werte und Kommentare bleiben. Von Hand geht das mit `sudo layra --config /etc/layra/config.yml --update-config`. Fehlt ein Eintrag, gilt bis dahin der Standardwert.
- Hattest du früher in der config.yml unter `web` ein Passwort gesetzt, wurde daraus beim Update automatisch dein erster Benutzer. Das Passwort in der config.yml wird danach nicht mehr gebraucht.
- **Handy und Ersatzcodes weg?** Auf dem Server: `sudo -u layra layra --config /etc/layra/config.yml --reset-2fa niklas`. Danach reicht zu Hause wieder das Passwort, und du richtest die Zwei-Faktor-Anmeldung neu ein.

### Anmelden mit Passwortmanager

Die Anmeldeseite hat Benutzername, Passwort und Code auf einer Seite. Bitwarden und andere Passwortmanager füllen so alles in einem Zug aus, und Layra meldet dich an, sobald der Code vollständig ist. Ohne Zwei-Faktor-Anmeldung lässt du das Feld für den Code leer. Einen Ersatzcode gibst du im zweiten Schritt ein: erst nur Name und Passwort, dann **Ersatzcode verwenden**.

Damit der Passwortmanager auch den Code kennt, trägst du den Schlüssel aus **Einstellungen → Benutzer** beim Einschalten der Zwei-Faktor-Anmeldung dort ein (in Bitwarden das Feld **Authenticator-Schlüssel**, bei Bitwarden selbst braucht das Ausfüllen des Codes ein Premium-Konto). Als Adresse gehört die Adresse in den Eintrag, unter der du Layra öffnest.

Auf dem iPhone schaltest du den Passwortmanager unter **Einstellungen → Allgemein → Automatisch ausfüllen & Passwörter** ein, auch für Bestätigungscodes, falls er dort dafür angeboten wird.

### Layra als App auf dem iPhone

1. Öffne Layra in Safari, am besten über deine Adresse mit `https`.
2. Tippe auf **Teilen** und dann auf **Zum Home-Bildschirm**. Fragt das iPhone, ob es als Web-App geöffnet werden soll, lass das eingeschaltet.
3. Öffne Layra über das neue Symbol und melde dich einmal an. Die App hat eine eigene Anmeldung, getrennt von Safari.

Layra läuft dann ohne Adressleiste wie eine App. PDFs und andere Dateien öffnen sich in einem Fenster in Layra. Mit **Teilen, drucken, sichern** kommst du zum Drucken, zu „Dateien“ und zu Mail oder Messenger. Das geht nur über `https`. Von langen PDFs zeigt das iPhone in der Vorschau eventuell nur die erste Seite, geteilt und gedruckt werden immer alle. **Neu laden** steht im Menü ☰ ganz unten.

Ist Layra nicht zu erreichen, zeigt die App eine Hinweisseite und versucht es von selbst wieder. Ohne Verbindung kannst du nicht arbeiten, auf dem iPhone werden keine Daten gespeichert. Auf Android geht es genauso: in Chrome im Menü **Zum Startbildschirm hinzufügen**.

### Zugriff von unterwegs

Layra lässt sich auf zwei Wegen von außerhalb benutzen:

- **Eigene Adresse mit HTTPS**, zum Beispiel `https://layra.example.org`, über einen Webserver, der die Anfragen weiterreicht (Reverse-Proxy). Das geht von jedem Gerät aus. Die Anmeldeseite sieht dann aber jeder, deshalb kommt von außen nur hinein, wer Passwort und Code hat.
- **VPN**, zum Beispiel WireGuard im Router. Layra ist dann aus dem Internet gar nicht zu sehen, dafür brauchst du auf jedem Gerät die VPN-App. Geräte im VPN zählen als eigenes Netz.

**Leite den Port 8090 nie direkt ins Internet weiter.** Ohne HTTPS gehen Passwort und Code lesbar durch das Netz. Dasselbe gilt für den MQTT-Broker und die Datenbank.

So richtest du die eigene Adresse ein:

1. **Zwei-Faktor-Anmeldung einschalten**, solange du zu Hause bist, und die Ersatzcodes speichern. Das gilt für jeden Benutzer, der von außen hineinsoll.
2. **DNS-Eintrag** für die neue Adresse anlegen, bei deinem Domain-Anbieter. Er zeigt auf den Webserver.
3. **Webserver einrichten**: Zertifikat holen (zum Beispiel mit certbot von Let's Encrypt) und die Anfragen an Layra weiterreichen. Beispiele für Apache und nginx stehen unten.
4. **Prüfen, ob Layra die Besucher richtig erkennt**: Melde dich mit dem Handy ohne WLAN an und schau unter **Einstellungen → Benutzer → Wo du angemeldet bist** nach. Dort muss die öffentliche Adresse deines Handys stehen. Steht dort eine Adresse aus deinem eigenen Netz, fehlt `X-Forwarded-For`, und Layra hält jeden Besucher für jemanden aus deinem Netz.

Für **Apache** (Module `ssl`, `proxy`, `proxy_http` und `headers`):

```
<VirtualHost *:443>
    ServerName layra.example.org
    SSLEngine on
    SSLCertificateFile /etc/letsencrypt/live/layra.example.org/fullchain.pem
    SSLCertificateKeyFile /etc/letsencrypt/live/layra.example.org/privkey.pem
    Header always set Strict-Transport-Security "max-age=31536000"
    RequestHeader set X-Forwarded-Proto "https"
    ProxyPreserveHost On
    ProxyPass "/api/shop/" "!"
    ProxyPass "/" "http://10.0.0.2:8090/"
    ProxyPassReverse "/" "http://10.0.0.2:8090/"
</VirtualHost>
```

Für **nginx**:

```
server {
    listen 443 ssl;
    server_name layra.example.org;
    ssl_certificate /etc/letsencrypt/live/layra.example.org/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/layra.example.org/privkey.pem;
    add_header Strict-Transport-Security "max-age=31536000" always;
    client_max_body_size 2g;
    location /api/shop/ { return 404; }
    location / {
        proxy_pass http://10.0.0.2:8090;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
        proxy_read_timeout 300s;
    }
}
```

Statt `10.0.0.2` trägst du die Adresse des Layra-Servers ein. Die Zeile mit `/api/shop/` sperrt die Schnittstelle für den Shop von außen. Lass sie weg, wenn dein Shop auf einem anderen Server läuft und Layra über diese Adresse erreicht.

Gut zu wissen:

- Layra liest die Adresse der Besucher aus `X-Forwarded-For`. Apache schickt das von selbst mit. Steht der Webserver nicht in deinem eigenen Netz, trag seine öffentliche Adresse in der config.yml unter `web` bei `trustedProxies` ein.
- Als eigenes Netz zählen private Adressen (`10.…`, `172.16.…` bis `172.31.…`, `192.168.…`, `fd…`), der Server selbst und Tailscale (`100.64.…` bis `100.127.…`). Öffnest du zu Hause die Adresse aus dem Internet, bist du für Layra von außen da.
- Meldest du dich über HTTPS an, gilt das Anmelde-Cookie nur über HTTPS.
- Laufen Shop, Webserver und Layra auf demselben Server, setz in der config.yml unter `web` den Wert `bind: 127.0.0.1`. Dann ist Layra aus dem restlichen Netz nicht direkt erreichbar.
- Steht Layra auf einem gemieteten Server, legst du das erste Konto durch einen SSH-Tunnel an: `ssh -L 8090:127.0.0.1:8090 dein-server`, dann `http://localhost:8090` öffnen und dort auch die Zwei-Faktor-Anmeldung einschalten.

### Was du zuerst einrichtest

1. **Einstellungen → Kosten**: Strompreis, Anschaffungspreis und Lebensdauer des Druckers, Wartung, Gewinnmarge.
2. **Einstellungen → Firma & Rechnung**: deine Firmendaten, Bankverbindung und Logo (siehe unten).
3. **Einstellungen → E-Mail**: dein Mail-Konto, damit Layra Bestätigungen, Angebote und Rechnungen verschicken kann (optional).
4. **Lager**: deine Spulen mit Kaufpreis anlegen.
5. Drucker einschalten. Sobald sie Daten senden, erscheinen sie auf der Seite **Drucker** und in den Einstellungen.

## Übersicht

Die Startseite zeigt **Umsatz**, **Kosten** und **Gewinn**. Oben schaltest du zwischen **Monat** und **Jahr** um und blätterst mit den Pfeilen. Ein Klick auf eine Zeile bei **Kosten im Einzelnen** zeigt, woraus sich der Betrag zusammensetzt. Beträge mit „~“ sind geschätzt.

**Wann zählt ein Verkauf?** An dem Tag, an dem die Rechnung geschrieben ist, ohne Rechnung am Tag des Kaufs bei eBay oder Etsy. Alle Kosten dieses Verkaufs zählen am selben Tag. Stornierte Aufträge und Rechnungen zählen nicht. Was ein Käufer bei eBay zurückbekommen hat, geht vom Umsatz ab.

**Diese Kosten rechnet Layra selbst:**

- **Herstellung**: die Kosten der Positionen, also Filament, Strom, Verschleiß und Extras.
- **Arbeitszeit**: deine Zeit für die verkauften Teile, wie sie in der Kalkulation steht, mal Stundensatz. Sie zählt als Kosten wie im Angebot auch, ist aber kein ausgegebenes Geld. Beim Gewinn steht deshalb dabei, wie viel du zusätzlich für deine Arbeit bekommst. Fehlt bei einer Position die Kalkulation, kennt Layra keine Arbeitszeit.
- **Fehldrucke**: abgebrochene Drucke, die in keinem Auftrag stehen und nicht im Inventar sind. Private Drucke zählen nicht mit.
- **eBay-Verkaufsgebühren**: Provision und Fixgebühr, einmal je Verkauf.
- **eBay-Angebotsgebühren**: Jedes Festpreisangebot kostet beim Einstellen und danach jeden Monat noch einmal, auch wenn nichts verkauft wird. Layra merkt sich, wann ein Angebot online ging, und zieht die Gebühr an jedem dieser Tage ab, bis du es beendest. Entwürfe kosten nichts. Den Betrag änderst du unter Einstellungen → eBay. Angebote, die beim Update schon online waren, zählen ab dem Update.
- **Porto**: was dich der Versand laut Versandart kostet.
- **Verpackung**: womit du das Paket und die Teile selbst verpackt hast, mit dem Einkaufspreis aus **Lager → Verpackung**. Hast du einem Paket nichts zugeordnet, nimmt Layra für das Paket den Betrag, den du unten bei **Verpackung je Paket ohne Zuordnung** einträgst. Beides zusammen zählt nie, nur die Eigenverpackung der Teile kommt immer dazu. Trag den Einkauf von Kartons deshalb nicht noch einmal bei den eigenen Kosten ein.

**Eigene Kosten**: Alles andere trägst du mit **+ Kosten eintragen** selbst ein, zum Beispiel Verpackungslizenz, Domain oder Werkzeug. Kosten können einmalig sein, jeden Monat oder jedes Jahr kommen. Layra zieht den ganzen Betrag an dem Tag ab, an dem er fällig ist. Endet ein Vertrag, trag bei **Letzter Tag** das Ende ein, dann bleiben die vergangenen Monate richtig.

**Kommt noch dazu** zeigt, was bis zum Ende des Zeitraums noch fällig wird. Das ist noch nicht vom Gewinn abgezogen.

**Lagerwert** zeigt, was gerade auf Lager liegt, immer mit dem Stand von jetzt, egal welchen Monat du ansiehst. Unter **Jetzt auf Lager** steht, woraus er besteht. Ein Klick auf eine Zeile öffnet die Seite dazu.

- **Filament**: was auf den Spulen noch übrig ist, zum Kaufpreis der Spule. Archivierte Spulen zählen nicht mit.
- **Fertige Teile**: der Bestand im Inventar zu Herstellungskosten mit Eigenverpackung und der kalkulierten Arbeitszeit. Darunter steht, was sie zum Verkaufspreis bringen.
- **Verpackung**: Kartons und Material zum durchschnittlichen Einkaufspreis.

Steht dort „ohne Preis“, fehlt bei einer Spule, einem Artikel oder einem Material der Preis, und der Lagerwert ist in Wirklichkeit höher. Der Lagerwert ist nicht vom Gewinn abgezogen.

Neue Spulen zählen nicht als Kosten, wenn du sie kaufst, sondern erst mit dem Teil, das daraus gedruckt und verkauft wurde. Für die Steuer (EÜR) gilt das nicht: Dort zählt, wann du bezahlt hast.

## Drucker

Ganz oben steht **Zu tun**: alles, was bei deinen Aufträgen gerade auf dich wartet, das Dringendste zuerst (siehe Aufträge → Zu tun). Ist nichts offen, fehlt die Karte.

Darunter siehst du Kennzahlen: Spulen im Lager, verfügbares Filament, Wert des Filaments, fast leere Spulen sowie Drucke und Kosten des laufenden Monats (ohne private Drucke). Sind Spulen fast leer, stehen sie darunter mit ihrem Rest, die leerste zuerst.

Danach hat jeder Drucker eine Karte mit Status (druckt, pausiert, bereit, aus), Fortschritt, Temperaturen und den Druckköpfen. Bei jedem Druckkopf steht die geladene Spule.

- **Snapmaker U1** meldet, welches Filament geladen ist (über RFID oder was du am Touchscreen eingestellt hast). Layra sucht dann im Lager die passende Spule und ordnet sie automatisch zu:
  - Das **Material** muss stimmen (PLA, PETG …).
  - Die **Farbe** muss nicht exakt gleich sein. Layra erkennt den Grundton (Rot, Blau, Grün …) und nimmt darin die ähnlichste Spule. Ein Blau vom Touchscreen findet also auch deine dunklere blaue Spule, ein Rot aber nie die orange oder braune. Der erkannte Grundton steht beim Druckkopf neben dem Material.
  - Heißt eine Spule zum Beispiel „Rot“ und ihr Farbton passt nicht dazu, zählt der Name.
  - Meldet der Drucker eine Variante (Matte, Silk …) oder einen Hersteller, werden passende Spulen bevorzugt.
  - Layra nimmt nur **angebrochene Spulen**, zuerst die, die **zuletzt in diesem Druckkopf** war. Eine **geschlossene Spule** ordnest du von Hand zu.
- **AnkerMake-Drucker** (kein RFID) und **Fremdspulen** ordnest du einmal von Hand zu: im Auswahlfeld beim Druckkopf die Spule wählen. Danach merkt sich Layra die Spule: Startet ein Druck auf einem AnkerMake ohne Zuordnung, nimmt Layra automatisch wieder die zuletzt benutzte Spule (wenn sie noch Rest hat und nicht in einem anderen Drucker steckt).
- **Eine Spule steckt immer nur in einem Druckkopf.** Spulen, die schon einem anderen Drucker oder Druckkopf zugeordnet sind, sind im Auswahlfeld ausgegraut (mit „in Drucker T1“). Willst du sie umstecken, stell sie dort zuerst auf „— keine Spule —“. Die automatische Zuordnung nimmt ebenfalls nur freie Spulen.
- **Nachbuchen**: Lief ein Druck ohne zugeordnete Spule, ist der Verbrauch trotzdem erfasst. Ordnest du die Spule danach zu (von Hand oder automatisch), bucht Layra den Verbrauch des laufenden Drucks und der Drucke der letzten 6 Stunden auf diesem Druckkopf auf die Spule nach. Die Meldung zeigt dann, wie viel nachgebucht wurde.

Ein Drucker zeigt immer nur so viele Druckköpfe, wie er hat, auch wenn er ausgeschaltet ist (AnkerMake: einer, Snapmaker U1: vier). Neben dem Namen steht, über welche Anbindung er kommt: **Snapmaker** oder **AnkerMake**.

Ist eine Bauraumheizung (Panda Breath) oder ein Strommessgerät eingerichtet, zeigt die Karte deren Werte mit an. Die Zeile mit dem ⚡ zeigt die aktuelle Leistung: **Drucker**, **Heizung** und **Gesamt** getrennt, dahinter den Verbrauch des laufenden Drucks in kWh. Werte mit einem Messgerät sind gemessen, Werte mit **ca.** sind geschätzt (eingetragene Leistung des Druckers bzw. Nennleistung der Heizung). Hängen Drucker und Heizung an einer gemeinsamen Steckdose, ist der Druckerwert die Messung abzüglich der Heizung. Ein grünes ⚡ heißt, dass mindestens ein Messgerät aktuelle Daten liefert.

## Lager

Hier verwaltest du deine Spulen.

### Spule anlegen

Klicke auf **+ Spule einpflegen** und fülle aus:

- **Zustand**: **neu, geschlossen** (Standard) oder **gebraucht, angebrochen**, siehe unten
- Nur bei gebrauchten Spulen: Wieg die Rolle und trag das **Gesamtgewicht mit Rolle** und das Gewicht der **Leerrolle** ein, Layra rechnet daraus **Noch drauf (g)**. Den Rest kannst du dort auch direkt eintragen. Hat der gewählte Filamenttyp noch kein Leerrollengewicht, merkt Layra es sich dort für die nächste Spule.
- **Material** (PLA, PETG …), **Typ / Variante** (Basic, Matte, Silk) und **Hersteller**
- **Farbe**: Klick ins Feld und wähle aus der Liste. Oben stehen allgemeine Farben wie Schwarz, Weiß und Rot, darunter die Farben von Bambu Lab, sortiert nach Sorte. Beim Hersteller Bambu Lab stehen dessen Farben oben. Tippst du etwas ein, wird die Liste kürzer, zum Beispiel mit „blau“ oder „matte“. Fehlt deine Farbe, schreib einfach den Namen und stell unter der Liste den Farbton ein.
- **Volle Spule, Filament (g)**: was auf der neuen Spule war, z. B. 1000 für eine 1-kg-Spule, auch wenn sie schon angebrochen ist
- **Kaufpreis volle Spule (€)**: daraus rechnet Layra den Preis pro Gramm
- **Leerrolle (g)**: Gewicht der leeren Spule, nötig fürs Wiegen
- Durchmesser, Kaufdatum, Lagerort
- **Anzahl Spulen**: legt mehrere gleiche Spulen auf einmal an

Hast du Filamenttypen angelegt, wählst du oben im Feld **Filamenttyp** eine Vorlage, und alle Felder sind ausgefüllt. Mit dem Haken **Auch als Filamenttyp speichern** wird aus einer neuen Spule gleich eine Vorlage für die nächste.

### Geschlossene und angebrochene Spulen

Neue Spulen sind **geschlossen**, also noch verpackt. Layra ordnet eine geschlossene Spule nie von selbst zu und bucht nichts von ihr ab.

- Legst du eine neue Spule ein, wähle sie einmal auf der Seite **Drucker** beim Druckkopf aus. Sie gilt dann als **angebrochen**, und ab da erkennt Layra sie automatisch.
- Druckst du schon, bevor du sie ausgewählt hast, geht nichts verloren: Layra bucht den Verbrauch nach (siehe **Nachbuchen** oben).
- Passt eine geschlossene Spule genau zu Farbe oder Variante, die der Drucker meldet, und eine angebrochene nur ungefähr, ordnet Layra nichts zu. Wähle dann selbst.
- Eine Spule gilt auch als angebrochen, wenn du sie in den Trockner legst, Verbrauch auf sie buchst oder beim Wiegen weniger als voll einträgst.
- Unter **Bearbeiten → Status** stellst du den Zustand selbst um, zum Beispiel zurück auf geschlossen, falls du die falsche gewählt hast. Solange eine Spule in einem Drucker steckt, geht das nicht.
- Ist eine Spule leer, archiviere sie. Hat sie in Layra noch einen Rest, nimmt Layra sonst sie statt der neuen.

### Filamenttypen

Filamenttypen sind Vorlagen für Sorten, die du immer wieder kaufst, zum Beispiel „Elegoo PLA+ Schwarz“. Du öffnest sie im Lager mit dem Knopf **Filamenttypen**.

- **+ Typ anlegen**: Hersteller, Material, Variante und Gewicht eintragen. **Farbe** und **Preis** sind freiwillig. Was du einträgst, steht später bei jeder neuen Spule schon da, und du kannst es dort ändern. Einen fehlenden Preis trägst du bei der Spule ein.
- **Typ für alle Farben**: Lass die **Farbe** leer, zum Beispiel bei „Snapmaker PLA SnapSpeed“. Die Farbe wählst du dann bei jeder Spule selbst. Der Typ zeigt darunter, welche Farben du im Lager hast.
- **+ Spule**: legt eine neue Spule dieses Typs an. Das Formular ist schon ausgefüllt, du änderst nur noch Kaufdatum, Lagerort oder Anzahl.
- **Im Lager** zeigt, wie viele aktive Spulen des Typs du hast und wie viel Filament noch drauf ist. Dazu zählen alle Spulen mit gleichem Hersteller, Material und Variante, auch ältere und solche mit anderem Preis. Gibt es von einer Sorte mehrere Typen, zählt eine Spule zu dem mit ihrer Farbe, sonst zu dem für alle Farben.
- Ändert sich der Preis, passt du ihn beim Typ an. Bestehende Spulen behalten ihren Kaufpreis.
- Löschst du einen Typ, bleiben seine Spulen im Lager.

### Farben im Shop

Unter **Lager → Farben im Shop** legst du fest, welche Farben Kunden je Filamentart wählen können, wenn sie im Shop ein eigenes Modell drucken lassen.

- **+ Farbe**: Filamentart (z. B. PLA oder PETG) und Farbe aus der Liste wählen oder einen eigenen Namen eintippen.
- **Aus dem Lager übernehmen**: zeigt die Farben deiner Spulen und Filamenttypen, die noch fehlen. Du hakst an, was in den Shop soll.
- Sobald eine Farbe eingetragen ist, zeigt der Shop nur noch diese Liste. Filamentarten ohne Farbe fehlen dann in der Auswahl, und „Andere Farbe“ gibt es nicht mehr. Ist die Liste leer, zeigt der Shop wie bisher alles, was im Lager ist.
- Eine Farbe darf auch eingetragen sein, wenn du sie gerade nicht hast. Der Shop schreibt dann dazu, dass sie erst nachbestellt wird und der Druck länger dauern kann. Im Auftrag steht in der internen Notiz, was fehlt.
- **Auf Lager** heißt: Mindestens eine Spule hat noch genug Rest (Einstellungen → Shop-Anbindung → **Farbe auf Lager ab**). Spulen zählen dazu, wenn Material und Farbname gleich sind oder der Farbton fast derselbe ist.

Der Shop übernimmt Änderungen nach spätestens 10 Minuten. Die Farben deiner fertigen Artikel ändern sich dadurch nicht.

### Restmenge und Nachwiegen

Das Lager ist aufgeteilt in **Angebrochen** und **Geschlossen**, jeweils mit Anzahl, Gewicht und Wert. Archivierte Spulen stehen darunter, wenn du sie einblendest.

Jede angebrochene Spule zeigt Füllstand, Restgewicht und Restwert. Spulen unter der Warngrenze (Einstellungen → „Warnung fast leer“) werden markiert, im Lager und beim Druckkopf: **fast leer** oder **leer**.

Läuft gerade ein Druck mit einer Spule, auf der höchstens noch 80 g sind, schickt dir Layra eine Mail, je Druck und Spule nur eine. Das gilt auch, wenn ein Druck schon mit so wenig Rest anfängt. Für Spulen, die nur im Lager liegen, kommt keine Mail. Die Spule muss dafür dem Druckkopf zugeordnet sein. Grenze und Schalter findest du unter Einstellungen → E-Mail.

Weicht der Bestand von der Wirklichkeit ab, klicke bei der Spule auf **Wiegen** und gib entweder das **Gesamtgewicht mit Rolle** ein (die **Leerrolle** daneben wird abgezogen und gespeichert) oder direkt das Restgewicht.

Steht bei einer angebrochenen Spule ein falsches Gewicht der vollen Spule, zum Beispiel der Rest („23 g von 23 g“), stimmen €/kg, Restwert und Druckkosten nicht. Hat ihr Filamenttyp denselben Preis, aber ein anderes Gewicht, zeigt das Lager einen Hinweis. Mit **Richtigstellen** übernimmt Layra das volle Gewicht aus dem Typ, der Rest bleibt gleich, und die Kosten der Drucke mit dieser Spule werden neu gerechnet.

Leere Spulen setzt du über **Bearbeiten → Status** auf **archiviert (aufgebraucht)**. Sie verschwinden aus den Auswahllisten, die Drucke behalten aber ihre Zuordnung. Mit dem Haken **Archivierte** blendest du sie wieder ein.

### Verpackung

Über den Knopf **Verpackung** im Lager verwaltest du Kartons, Versandtaschen, Beutel und Schachteln für fertige Teile, Polster und Klebeband.

**+ Material** nimmt etwas neu auf:

- **Art** und **Bezeichnung**, zum Beispiel „Karton M“. Beutel und Schachteln, in denen du fertige Teile aufbewahrst, nimmst du als **Produktverpackung** auf.
- **Innenmaß** in cm: Danach sucht Layra beim Verpacken den passenden Karton aus.
- **Anzahl** und Preis: Trag ein, was du zusammen bezahlt hast, oder den Preis je Stück. Das andere rechnet Layra aus.
- **Einheit**: Stück, bei Klebeband Meter. Eine Rolle mit 66 m trägst du mit der Anzahl 66 ein.
- **Bei jedem Paket dabei**: Diese Menge ist beim Verpacken schon eingetragen, zum Beispiel 1,5 m Klebeband.
- **Erinnern, wenn weniger als**: Dann steht das Material unter **Zu tun** zum Nachkaufen.

Hast du Nachschub gekauft, klick auf **Nachgekauft** und trag Menge und Preis ein. Hat sich der Preis geändert, rechnet Layra mit dem Durchschnitt aus altem Bestand und neuem Einkauf. Stimmt der Bestand nicht, korrigierst du ihn unter **Bearbeiten**.

**Beim Verpacken** wählst du im Auftrag beim Schritt **Kontrollieren und verpacken** den Karton. Kennt Layra die Größe der Teile, ist der kleinste passende Karton schon ausgewählt. Mit **+ Material** kommt weiteres dazu, auch ein zweiter Karton. Ein Klick auf **Verpackt** zieht alles vom Bestand ab und rechnet es beim Auftrag als Kosten mit. Hast du dich vertan, öffne den Schritt noch einmal, ändere die Auswahl und klick auf **Material speichern**. Der Bestand wird dann richtiggestellt. Ein Auftrag behält den Preis vom Tag des Verpackens.

Schickst du zwei Aufträge in einem Karton, ordne ihn nur einem davon zu.

### Eigenverpackung fertiger Teile

Bewahrst du fertige Teile schon verpackt auf, zum Beispiel im Plastikbeutel, teilst du das dem Artikel zu:

- **Im Inventar**: Klick beim Artikel auf **Verpackung** und wähl Material und Menge je Stück. Liegen schon Teile auf Lager, kannst du die gleich mitnehmen. Hat der Artikel Varianten, gilt es für alle oder nur für eine.
- **Beim Einlagern**: Bei **Ins Inventar** und **+** steht die Verpackung des Artikels schon da. Du kannst sie ändern oder zum ersten Mal wählen. Mit **Für diesen Artikel merken** gilt sie auch für die nächsten Teile.

Ab dann nimmt Layra die Verpackung bei jedem Einlagern vom Verpackungsbestand, auch wenn es einen Druck selbst einlagert. Ihr Preis zählt zu den Kosten je Stück, zum Lagerwert und zum Gewinn beim Artikel. Geht ein Teil in einen Auftrag, zählt sie dort bei **Verpackung**, zusätzlich zum Karton. Beim Schritt **Kontrollieren und verpacken** steht, was schon verpackt ist, du trägst es nicht noch einmal ein. Druckst du ein Teil erst für den Auftrag, ist seine Eigenverpackung beim Verpacken schon mit ausgewählt.

Kommt Ware zurück ins Lager, kommt sie mit ihrer Verpackung zurück. Nimmst du eine Buchung aus einem Druck zurück oder korrigierst du den Bestand beim Artikel nach unten, geht das Material wieder ins Verpackungslager. Beim Ausbuchen mit **−** entscheidest du das mit einem Haken.

### Filamenttrockner

Über den Knopf **Trockner** im Lager kommst du zu deinen Filamenttrocknern (z. B. Sunlu FilaDryer S4). Dort siehst du jeden Trockner mit seinen Spulenplätzen, die laufende Trocknung, den Verlauf aller Trocknungen und oben die Stromkosten des Monats und des Jahres. Läuft eine Trocknung, steht der Trockner auch auf der Seite **Drucker** unter den Druckern, und im Lager hat die Spule ein Abzeichen mit dem Namen des Trockners. Nach der Trocknung steht dort „getrocknet vor … Tagen“.

**Trockner anlegen**: **+ Trockner**, dann bei **Vorlage** z. B. „Sunlu FilaDryer S4“ wählen (4 Spulenplätze, höchstens 70 °C). Für einen anderen Trockner trägst du Name, Spulenplätze und die höchste Temperatur selbst ein.

- **Ø Leistung (W)**: durchschnittlicher Verbrauch für die Schätzung, wenn kein Messgerät misst. Ein Trockner heizt nicht durchgehend, der S4 hat zwar 320 W Nennleistung, braucht im Mittel aber deutlich weniger. Lässt du das Feld leer, schätzt Layra mit 150 W. Hat ein Messgerät mindestens zwei Trocknungen von mindestens 30 Minuten gemessen, nimmt Layra stattdessen den gelernten Durchschnitt.
- **Strommessgerät (optional)**: genau wie bei den Druckern (siehe Einstellungen → Strommessgeräte), mit denselben Vorlagen, z. B. Shelly PM Mini Gen3.

**Mit Druckern koppeln**: Läuft das Filament eines Druckkopfs durch den Trockner (z. B. je zwei Köpfe beider Snapmaker in den S4), koppelst du unter **Trockner bearbeiten → Kopplung mit Druckern** jeden Platz mit seinem Druckkopf. Dann gilt:

- Der Platz zeigt immer, was am Drucker eingestellt ist: die zugeordnete Spule, oder, wenn keine zugeordnet ist, das Filament, das der Drucker meldet (mit „keine Spule zugeordnet“). Am Platz steht ↔ mit Drucker und Druckkopf.
- Die Spule eines gekoppelten Platzes änderst du auf der Seite Drucker, nicht im Trockner. Im Dialog der Trocknung sind diese Plätze deshalb gesperrt.
- Jede Trocknung übernimmt die Spulen der gekoppelten Druckköpfe. Wird während einer Trocknung am Drucker eine andere Spule eingestellt, kommt sie zur Trocknung dazu.
- Auf der Seite Drucker zeigt der Druckkopf, mit welchem Trocknerplatz er gekoppelt ist und ob der Trockner gerade trocknet (das Abzeichen ist dann blau).
- Ein Druckkopf kann nur mit einem Trocknerplatz gekoppelt sein.

**Trocknung ohne Messgerät**: Beim Trockner auf **Trocknung starten**, die Spulen auf die Plätze verteilen, Temperatur und Dauer eintragen. Layra schlägt beim Auswählen der Spulen Temperatur und Dauer passend zum Material vor (z. B. PLA 50 °C, PETG 65 °C, je 6 Stunden; bei gemischten Spulen die niedrigste Temperatur, und nie mehr, als der Trockner schafft). Nach der Dauer endet die Trocknung von selbst, mit **Beenden** auch früher. Ohne Dauer läuft sie, bis du sie beendest.

**Trocknung mit Messgerät**: Du musst nichts tun. Zieht der Trockner mehr als 15 W, beginnt eine Trocknung (im Verlauf als **auto** markiert) mit den Spulen der letzten Trocknung. Ist er 10 Minuten aus, endet sie. Liefert das Messgerät 30 Minuten lang nichts mehr, endet eine automatisch gestartete Trocknung mit der letzten Meldung. Sind andere Spulen drin, änderst du sie mit **Trocknung bearbeiten**. Startest du eine Trocknung von Hand, endet sie erst, wenn der Trockner an war und dann ausgeht.

**Trocknung nachtragen**: Für eine Trocknung von früher wählst du Trockner, Start, Spulen und Dauer. Sie wird gleich als beendet gespeichert, mit dem geschätzten Verbrauch.

Gemessene Trocknungen rechnen mit dem echten Verbrauch, alle anderen mit der Ø Leistung (im Verlauf „geschätzt“, in der Karte „ca.“). Die Kosten einer Trocknung rechnet Layra beim Ende mit dem Strompreis aus Einstellungen → Kosten und speichert sie. Ein späterer neuer Strompreis ändert alte Trocknungen also nicht.

**Trocknungskosten in den Druckkosten**: Endet eine Trocknung, verteilt Layra ihre Kosten zu gleichen Teilen auf die Spulen der Trocknung, und zwar auf das Filament, das zu dem Zeitpunkt noch auf der Spule war. Beispiel: 0,40 € für zwei Spulen mit je 800 g Rest ergibt 0,20 € je Spule, also 0,25 € pro kg. Um diesen Betrag steigt der Preis pro Gramm der Spule, und alle späteren Drucke mit ihr rechnen ihn mit (Drucke von vorher bleiben, wie sie sind). Im Lager steht unter €/kg „inkl. … Trocknung“. Der **Restwert** und der **Lagerwert** bleiben beim Kaufpreis. Änderst du die Spulen einer beendeten Trocknung oder löschst du sie, rechnet Layra die Verteilung neu bzw. nimmt sie zurück.

## Drucke

Jeder Druck wird automatisch erfasst, sobald ein Drucker über MQTT meldet, dass er druckt. Die Liste zeigt Start, Drucker, Datei, Status, Dauer, das verbrauchte Filament je Druckkopf, die Kosten und den Verkaufspreis-Vorschlag (Kosten plus Marge).

Pausen, Aufheizen und Rückzüge des Filaments gehören zum selben Druck. **unterbrochen** erscheint nur, wenn ein Druck ohne Abschlussmeldung endet und der Drucker schon den nächsten Druck meldet (andere Datei oder neu gestartete Druckzeit).

Fährst du mit der Maus über die Kosten, siehst du die Aufteilung: **F** Filament, **S** Strom, **V** Verschleiß. Ein ⚡ bedeutet, dass der Strom von einem Strommessgerät gemessen und nicht geschätzt wurde.

### Was du hier tun kannst

- **Spule nachträglich zuordnen**: War beim Druck keine Spule zugeordnet, wählst du sie im Auswahlfeld. Der Verbrauch wird dann abgebucht.
- **ändern**: Verbrauch auf eine andere Spule umbuchen (die alte bekommt ihn zurück).
- **Modell**: Druck mit einem Modell aus der Bibliothek verknüpfen (siehe Modelle). Drucke, deren Datei so heißt wie ein Modell, verknüpft Layra von selbst. Das verknüpfte Modell steht mit kleinem Bild unter dem Dateinamen; ein Klick darauf ändert oder entfernt die Verknüpfung.
- **Bearbeiten**: **Notiz** (z. B. Kundenname oder Zweck), **Schichthöhe** und **aktives Cover**. Die Schichthöhe meldet snapmaker2mqtt beim Snapmaker von selbst. Fehlt sie, z. B. bei älteren Drucken oder beim AnkerMake, kannst du sie hier nachtragen. Layra lernt daraus, wie schnell deine Drucker in jeder Qualität sind (siehe Einstellungen → Shop-Anbindung).
- **+ Auftrag**: Druck in einen bestehenden oder neuen Auftrag übernehmen. **Nur zuordnen** passt, wenn der Auftrag schon eine Position dafür hat: Preis und Positionen bleiben, der Druck zählt für den Ablauf und die echten Kosten. **Als neue Position** trägt ihn mit dem Preisvorschlag ein. Ein Druck kann nur zu einem Auftrag gehören, ein Auftrag aber beliebig viele Drucke haben. Mehrere auf einmal hakst du links an und klickst oben auf **Zu Auftrag** (siehe Aufträge → Drucke und Aufträge). Ist er schon zugeordnet, steht hier die Auftragsnummer als Link. Meistens musst du hier nichts tun, weil Layra den Auftrag am Dateinamen erkennt (siehe Aufträge → Drucke und Aufträge).
- **Privat**: für Drucke, die du für dich selbst machst. Sie zählen nicht bei den Kosten, weder auf der Startseite noch in den Kennzahlen über der Liste. Das Filament wird trotzdem von der Spule abgebucht, und Layra lernt aus ihnen weiter Stromverbrauch und Druckgeschwindigkeit. Das geht auch, während der Druck noch läuft, und für mehrere Drucke auf einmal, wenn du sie links anhakst. Private Drucke kommen nicht ins Inventar und in keinen Auftrag. Hat Layra die Teile schon selbst eingelagert, bucht es sie wieder aus. **Nicht privat** macht es rückgängig.
- **Archivieren**: nimmt alte Drucke, z. B. Testdrucke, aus der Liste. Mehrere auf einmal hakst du links an und klickst oben auf **Archivieren**. Es ändert sich nur die Anzeige: Filament, Kosten und die gelernten Werte (Stromverbrauch, Druckgeschwindigkeit) bleiben genau gleich. Archivierte Drucke stehen auch nicht mehr in der Auswahl beim Auftrag und nicht mehr unter „Zu tun“. Mit dem Haken **Archiv** oben rechts siehst du sie, **Zurückholen** macht es rückgängig. Die Kennzahlen oben gelten immer für die Liste, die du gerade siehst.
- **Löschen**: entfernt den Druck ganz, auch aus den Kosten und den gelernten Werten. Das Filament wird den Spulen wieder gutgeschrieben.

### Manueller Druck

Drucke von einem Drucker ohne MQTT-Anbindung (z. B. ein Bambu-Drucker oder ein geliehener Drucker) oder Drucke von vor der Layra-Einführung trägst du mit **+ Manueller Druck** ein:

1. Optional ein **Modell aus der Bibliothek**. Der Name wird dann übernommen, und wurde das Modell schon gedruckt, schlägt Layra die durchschnittliche Filamentmenge vor.
1. **Name des Drucks**, z. B. „Vase groß“.
2. **Drucker**: einen bekannten Drucker wählen oder einen beliebigen Namen eintippen. Leer bleibt „manuell“.
3. **Datum** und **Druckzeit** (Stunden und Minuten, aus dem Slicer).
4. **Filament**: pro Zeile eine Spule und die Menge in Gramm. Mit Spule wird die Menge im Lager abgebucht und mit dem Spulenpreis gerechnet. Ohne Spule gibst du den Preis pro kg an, dann wird nichts abgebucht. Mehrfarbige Drucke bekommen mehrere Zeilen.
5. Optional gleich einem **Auftrag** zuordnen (oder einen neuen anlegen).

Strom und Verschleiß rechnet Layra wie bei erfassten Drucken: mit der Leistung des Druckers aus den Einstellungen, sonst mit dem Durchschnittswert. Manuelle Drucke sind in der Liste mit **manuell** gekennzeichnet. Löschen bucht das Filament zurück.

## Modelle

Unter **Modelle** liegt deine Modell-Bibliothek: alle STL-, 3MF-, OBJ- und AMF-Dateien, die du druckst oder verkaufst, an einem Ort. Die Dateien liegen in der Layra-Datenbank und sind damit in jedem Backup enthalten.

- **+ Modelle hochladen**: eine oder mehrere Dateien wählen, zusammen bis 256 MB. Bei einer Datei gibst du gleich den Namen an (vorgeschlagen wird der Dateiname), dazu optional eine **Kategorie** (z. B. Halterungen, Deko, Kundenteile) und eine **Notiz** (Einstellungen, Quelle, Lizenz). Layra zeichnet für jedes Modell ein Vorschaubild in den Farben der Datei, wie bei Artikeln.
- **Preis schätzen** steht schon beim Hochladen im Fenster und später bei jedem Modell: Wähle Material, Qualität und Stück je Druck, dann siehst du Preisvorschlag, Selbstkosten, Gewicht und Druckzeit. Layra schätzt sie aus Größe und Volumen und rechnet Arbeitszeit, eBay-Gebühren und deine Marge ein. Die Schätzung geht von einem Material und einer Farbe aus. Genau wird es mit der Druckdatei.
- **Suchen** und **Kategorie** filtern die Liste. Jede Karte zeigt, wie oft das Modell gedruckt wurde und was ein Druck im Schnitt an Filament und Kosten gebraucht hat. Das hilft beim Preis.
- Ein Klick auf ein Modell öffnet es: Name, Kategorie und Notiz ändern, Datei herunterladen, die letzten Drucke sehen und
  - **Neue Version hochladen**: ersetzt die Datei. Artikel, die das Modell nutzen, bekommen die neue Datei und das neue Vorschaubild gleich mit (auch bei eBay, solange der Artikel keine eigenen Fotos hat).
  - **Druck erfassen**: öffnet den manuellen Druck mit diesem Modell.
  - **Zu Auftrag**: kopiert die Datei in einen bestehenden oder neuen Auftrag.
  - **✨ Bild erstellen**: zeigt das Modell vor einem schönen Hintergrund, zum Herunterladen oder für einen Artikel (siehe Artikel → Bilder mit neuem Hintergrund).
  - **Als 3D-Modell für Artikel …**: der gewählte Artikel bekommt dieses Modell (und damit sein Vorschaubild).
  - **Löschen**: entfernt das Modell. Drucke verlieren nur die Verknüpfung, Artikel und Aufträge behalten ihre Kopie der Datei. Gehört das Modell zu einer Variante, nimmst du es dort zuerst heraus.

**Drucke verknüpfen**: Meldet ein Drucker eine Datei, die so heißt wie ein Modell (Name oder Dateiname, Groß-/Kleinschreibung und Endungen wie `.gcode` oder `.gcode.3mf` egal), verknüpft Layra den Druck von selbst. Passen mehrere Modelle, entscheidest du unter **Drucke → Modell**.

**Aus Aufträgen und Artikeln in die Bibliothek**: Bei 3D-Dateien eines Auftrags (z. B. aus einer Shop-Anfrage) übernimmt **In Bibliothek** die Datei als neues Modell. Im Artikel-Dialog macht **In Bibliothek übernehmen** dasselbe mit dem 3D-Modell des Artikels. Umgekehrt holst du mit **+ Aus Bibliothek …** (Auftrag, Dateien) und **oder aus Bibliothek …** (Artikel, 3D-Modell) ein Modell aus der Bibliothek.

## Kalkulator

Mit dem Kalkulator rechnest du einen Preis für einen Druck aus, **bevor** du druckst, z. B. für eine Kundenanfrage.

1. **Bezeichnung**, Druckdauer aus dem Slicer, **Stück pro Druck**, Arbeitszeit (Nacharbeit, Verpacken), Extras (Magnete, Schrauben …), auf welchem **Drucker**, mit welchem **Material** und ob mit **aktivem Cover** gedruckt wird (Standard: wie beim Drucker eingestellt) (ohne Auswahl gilt das Material der ersten gewählten Spule). Das Feld **Bauraumheizung Ø (W)** bleibt leer, dann rechnet Layra mit dem gelernten Wert, oder mit der Nennleistung, solange für ein Material wie ABS noch nichts gelernt ist. 0 heißt ohne Heizung, eine Zahl gilt fest.
2. **Filament**: Spule wählen (dann gilt ihr Preis) oder frei mit Preis pro kg, dazu die Grammzahl aus dem Slicer.
3. **Verkauf über**: *eBay* (Standard), *Etsy* oder *direkt*. Bei eBay und Etsy schlägt Layra die Gebühren auf den Preis auf, damit deine Marge nach Abzug der Gebühren gleich bleibt. Die Plattformen berechnen ihre Gebühren auch auf den Versand, deshalb wählst du darunter die **Versandart** (Standard: die günstigste) oder trägst den **Versandpreis** ein, den der Käufer zahlt. Jedes Stück zählt als ein Verkauf. Die Gebührensätze kommen aus Einstellungen → eBay bzw. Etsy.

Rechts siehst du Filament, Strom, Verschleiß, einen Fehldruck-Puffer, Arbeitszeit, Extras, die Selbstkosten, die Marge, die **eBay- bzw. Etsy-Gebühren** und den **Verkaufspreis** (bei mehreren Stück auch pro Stück). Darunter steht der Preis ohne Gebühren (direkt).

Die Gebühren kommen nur einmal auf den Preis: Übernimmst du das Ergebnis in einen Auftrag oder als Artikel, ist der Preis schon mit Gebühren, die Kosten sind ohne. Das eBay-Angebot zum Auftrag nimmt den Preis der Positionen, wie er ist.

- **Zu Auftrag hinzufügen** legt das Ergebnis als Position in einen Auftrag (Menge = Stückzahl, Preis = Preis pro Stück, Kosten werden für die Gewinnübersicht mitgenommen).
- **Als Artikel speichern** legt daraus einen Artikel an, den du immer wieder verkaufen kannst.

### Gelernter Stromverbrauch

Ein Material wird immer mit ähnlichen Temperaturen gedruckt, nur die Druckzeit ändert sich. Deshalb lernt Layra aus gemessenen Drucken, wie viel Leistung ein Drucker mit einem Material im Schnitt braucht. Gezählt werden fertige Drucke ab 15 Minuten, deren Strom ein Messgerät gemessen hat (siehe **Einstellungen → Strommessgeräte**). Der Druckerwert kommt vom Messgerät des Druckers, der Heizungswert vom eigenen Messgerät der Bauraumheizung. Hängt die Heizung an der Druckersteckdose, zieht Layra sie ab, wenn sie ein eigenes Messgerät hat.

Ab **3 Drucken** nimmt Layra den Durchschnitt (Wattstunden ÷ Druckstunden der letzten 500 Drucke) statt der eingetragenen Leistung, und zwar in dieser Reihenfolge:

1. Drucker und Material, z. B. Snapmaker U1 mit PETG
2. das Material auf allen Druckern
3. der Drucker über alle Materialien
4. die eingetragene Leistung des Druckers, sonst die Ø Leistung aus den Einstellungen

Drucke mit und ohne aktives Cover lernt Layra getrennt, weil das Cover mehr Strom braucht. Gibt es mit Cover noch keine 3 gemessenen Drucke, nimmt Layra die eingetragene Leistung plus die Cover-Leistung. Die Heizung lernt Layra nur pro Material (Schritt 1 und 2), weil sie bei PLA meist aus ist und bei PETG oder ABS läuft. Eine Spule muss dem Druck nicht zugeordnet sein: Das Material nimmt Layra dann aus der Meldung des Druckers (RFID oder Touchscreen) oder aus dem Dateinamen, etwa „Platte_PLA_4h18m.gcode“. Ohne erkennbares Material zählt der Druck nur für den Drucker, in der Tabelle in der Zeile „alle“. Unter dem Strom im Ergebnis steht, welche Leistung verwendet wurde und woher sie kommt, z. B. „Drucker Ø 140 W (gelernt: Snapmaker U1, PETG, 3 Drucke)“. Die Tabelle **Gelernter Stromverbrauch** unten im Kalkulator zeigt alle gelernten Werte.

Braucht ein Material die Bauraumheizung (Haken unter **Einstellungen → Materialien**, bei ABS und ASA schon gesetzt), rechnet Layra ihre **Nennleistung** ein, solange für das Material noch nichts gelernt ist. Danach gilt nur noch der gelernte Wert. Die Nennleistung steht unter **Einstellungen → Drucker**. Ohne gewählten Drucker, also auch im Shop, nimmt Layra die höchste. Fehlt sie, warnt Layra im Kalkulator und in der Kalkulation des Auftrags, und unter **Zu tun** steht „Nennleistung der Bauraumheizung eintragen“, sobald du so ein Filament im Lager hast.

Die Preisschätzung im Shop (Druckservice) nutzt dieselben Werte für das gewählte Material, über alle Drucker.

Weil jeder Verkauf aus dem Druckservice über ein eBay-Angebot läuft, enthält die Preisschätzung im Shop die eBay-Gebühren schon (mit den Sätzen aus Einstellungen → eBay, auf Preis + günstigste Versandart, in die das Teil passt). Die Position im Auftrag und das eBay-Angebot „Reserviert für …“ übernehmen diesen Preis ohne weiteren Aufschlag.

## Inventar

Unter **Inventar** siehst du alle fertig gedruckten Teile, die gerade auf Lager liegen: Artikel, Lagerort, Stückzahl, Kosten und Preis pro Stück und den Wert. Oben stehen die Summen: Teile auf Lager, Warenwert (zu Kosten) und Verkaufswert.

- **Von selbst nach dem Druck**: Erkennt Layra am Dateinamen oder am verknüpften Modell, dass ein fertiger Druck ein Artikel ist, bucht es die Stück gleich ein (siehe „Drucke von Artikeln“).
- **Einbuchen aus einem Druck**: Unter **Drucke** hat jeder Druck den Knopf **Ins Inventar**. Wähle den Artikel (oder lege mit „+ Neuer Artikel …“ gleich einen an: Name aus dem Dateinamen, Preis aus dem VK-Vorschlag, Kosten = Druckkosten ÷ Stückzahl) und wie viele Stück der Druck ergeben hat. Danach steht beim Druck „Inventar 3×“.
- **Mehrere Artikel in einem Druck**: Klick beim Druck auf **Ins Inventar** und dann auf **Mehrere Artikel …** (siehe „Einen Druck aufteilen“).
- **Objekt aus mehreren Drucken** (z. B. Körper und Sockel getrennt gedruckt): Hake unter **Drucke** links alle Teildrucke an und klicke oben auf **Zusammen ins Inventar**. Du gibst an, wie viele fertige Objekte es sind. Bei einem neuen Artikel sind die Kosten die Summe aller Teildrucke ÷ Anzahl. Jeder Teildruck zeigt danach „Inventar 1×“, das Objekt zählt aber nur einmal.
- **+** und **−** öffnen ein Fenster, in dem du Stück und eine Notiz eingibst (z. B. „Messe“, „Ausschuss“).
- **Verlauf** zeigt jede Änderung des Artikels: wann, wie viel, Bestand danach und warum (Druck eingelagert, von Hand, für Auftrag, eBay-Verkauf, Bestand geändert). Die letzten Bewegungen aller Artikel stehen unten auf der Seite.
- **Löschen** fragt nach: **Nur Bestand löschen** setzt den Bestand auf 0, der Artikel bleibt. **Artikel löschen** entfernt den ganzen Artikel und beendet sein Angebot bei eBay und Etsy. Drucke, Aufträge und Rechnungen bleiben in beiden Fällen erhalten.
- **Verpackung** legt fest, worin fertige Teile verpackt sind (siehe „Eigenverpackung fertiger Teile“).
- **auch ohne Bestand** zeigt auch Artikel, von denen gerade nichts da ist.

Bei eBay eingestellte Artikel bieten den Inventarbestand an. Bei 0 Stück steht der Artikel auf „ausverkauft“, sobald du wieder etwas einbuchst, ist er wieder kaufbar. Damit eBay das Angebot bei 0 Stück nicht beendet, schaltest du einmal bei eBay in den Verkaufseinstellungen **Angebote bleiben aktiv, wenn der Artikel nicht mehr vorrätig ist** ein. Mit **Auch ohne Vorrat anbieten** bleibt ein Artikel auch bei 0 Stück kaufbar (siehe „Artikel bei eBay anbieten“).

## Artikel

Artikel sind feste Produkte oder Leistungen mit Preis: Shop-Artikel, Versand, Designarbeit, Montage. Du legst sie einmal an und übernimmst sie mit einem Klick in Aufträge.

- **Name**: steht fett auf der Rechnung.
- **Details**: stehen klein darunter (z. B. „PLA, Farbe nach Wahl“).
- **Verkaufspreis** und **Kosten** (nur für deine Gewinnübersicht). Darunter steht, was ein Druck braucht, was ein Stück kostet und welchen Preis Layra vorschlägt.
- **Auf Lager**: wie viele fertig gedruckte Stück du davon hast.
- **Stück je Druck**: so viele bucht Layra ein, wenn ein Druck dieses Artikels fertig ist.
- **Mindestbestand**: Sind weniger da, steht der Artikel unter **Zu tun** zum Nachdrucken. Mit 0 ist das aus. Bei Varianten gilt die Zahl für jede einzelne.
- **Versandart**: wie der Artikel verschickt wird (siehe Versandarten). Darunter steht, wie groß und schwer das Paket etwa wird, und in Rot, wenn es nicht in die Versandart passt. Fügst du den Artikel einem Auftrag hinzu, kommt der Versand automatisch als Position dazu, bei eBay ist es der Versand des Angebots.
- **Archiviert**: der Artikel bleibt erhalten, wird aber nicht mehr zur Auswahl angeboten.
- **Varianten**: wenn es den Artikel in mehreren Ausführungen gibt, zum Beispiel in Rot, Blau und Weiß (siehe nächster Abschnitt).

Mit dem Stern **☆** vor dem Namen machst du einen Artikel zum Favoriten (**★**). Favoriten zeigt der Shop oben auf der Startseite zuerst. Dort ist Platz für drei, bei mehr Favoriten erscheinen die neuesten. Freie Plätze füllt der Shop mit den übrigen Artikeln. Sichtbar wird das nur bei Artikeln, die online sind, und erst, wenn der Shop seine Artikel das nächste Mal abholt (alle 30 Minuten).

Mit **+ Auftrag** in der Artikelliste fügst du ihn direkt einem Auftrag hinzu. Ändern oder Löschen eines Artikels ändert keine bestehenden Aufträge oder Rechnungen.

### Artikel aus Dateien anlegen

Zieh Druckdatei, 3D-Modell und Fotos auf die Artikelliste oder auf das Feld oben im Fenster **Neuer Artikel**, gern alles auf einmal. Layra sortiert die Dateien selbst:

- **Druckdatei** (G-Code oder geslictes Projekt): füllt Name, Details, Kosten, **Stück je Druck** und den Preis aus. Der Preis enthält deine Marge und, wenn du über eBay verkaufst, die eBay-Gebühren. Von G-Code merkt sich Layra nur die Werte, nicht die Datei.
- **3D-Modell** (3MF, STL, OBJ, AMF): kommt an den Artikel und liefert das Vorschaubild. Ist keine Druckdatei dabei, schätzt Layra daraus Kosten und Preis, Material und Qualität stellst du unter dem Preisvorschlag ein. Eine Druckdatei oder der erste fertige Druck ersetzt die geschätzten Kosten, den Verkaufspreis änderst du selbst. Ein geslictes Projekt ist beides, Druckdatei und Modell.
- **Fotos** (JPG, PNG, WebP): werden die Bilder des Artikels.

Stimmt etwas nicht, klapp **Druckzeit, Filament und Arbeitszeit ändern** auf. Kosten und Preisvorschlag rechnen sofort mit. Ein neuer Artikel übernimmt die Arbeitszeit und den Haken **Bei eBay anbieten** vom letzten. Als Versandart nimmt Layra die günstigste, in die das Paket passt. Hast du beim letzten Artikel eine andere gewählt, zum Beispiel eine mit Sendungsverfolgung, nimmt Layra diese wieder.

Bei mehreren Druckdateien überlegt Layra, was gemeint ist. Liegt es falsch, stellst du es unter dem Preisvorschlag um:

- **Derselbe Artikel in anderer Farbe**: Druckzeit und Gewicht sind fast gleich. Aus `Box_Rot.gcode` und `Box_Blau.gcode` wird der Artikel „Box“ mit den Varianten Rot und Blau.
- **Teile, die zusammen ein Stück ergeben**: Die Namen fangen gleich an, zum Beispiel `Dose_Deckel.gcode` und `Dose_Boden.gcode`.
- **Verschiedene Artikel**: Die Namen haben nichts gemeinsam, zum Beispiel `Vase.gcode` und `Kabelclip.gcode`. Dann öffnet Layra für jede Datei einen eigenen Artikel, nach dem **Speichern** kommt der nächste. Fotos und Modelle kommen zu dem Artikel, mit dessen Namen sie anfangen: `Vase 1.jpg` und `Vase.stl` gehören zur Vase. So legst du viele Artikel in einem Rutsch an.

Bei einem Artikel, der schon da ist, geht dasselbe: Eine neue Druckdatei ändert die Kosten, den Verkaufspreis nur, wenn du beim Vorschlag auf **Übernehmen** klickst. Artikel ohne Druckdatei lernen Druckzeit und Filament aus ihrem ersten Druck.

### Drucke von Artikeln

Ist ein Druck fertig und erkennt Layra den Artikel, bucht es **Stück je Druck** in den Bestand, und eBay bekommt die neue Menge. Erkannt wird er am verknüpften Modell, am Namen der Druckdatei oder daran, dass der Dateiname mit dem Artikelnamen beginnt (`Wandhaken_PLA_1h9m.gcode` ist der Artikel „Wandhaken“). Steht noch etwas anderes im Namen, zum Beispiel ein Kundenname, bucht Layra nichts.

- **Erst die Aufträge**: Wartet ein Auftrag auf den Artikel, bekommt er die Stück zuerst, der mit der nächsten Frist vorn. Nur was übrig ist, geht ins Lager.
- **Varianten** erkennt Layra an ihrem eigenen 3D-Modell oder am Dateinamen (`Vase_Rot_PLA.gcode`), sonst an der Farbe der Spule. Ist es nicht klar, steht der Druck unter **Zu tun** und du wählst die Variante aus.
- **Fehldrucke** zählen nicht. War Layra beim Ende des Drucks nicht an, fragt es nach, ob er gelungen ist.
- **Stück je Druck auf 0** schaltet das Einbuchen für einen Artikel ab, zum Beispiel wenn ein Stück aus mehreren Drucken besteht. Ganz abschalten kannst du es unter Einstellungen → Automatik.

Eine falsche Buchung nimmst du im Inventar mit **−** zurück. Ordnest du den Druck danach einem Auftrag zu, rechnet Layra den Bestand von selbst neu.

### Einen Druck aufteilen

Liegen verschiedene Artikel auf einer Platte, teilst du den Druck auf, sobald er fertig ist:

1. Klick unter **Drucke** beim Druck auf **Ins Inventar** und dann auf **Mehrere Artikel …**.
2. Wähle in jeder Zeile den Artikel und trag die Stückzahl ein. **+ Artikel** fügt eine Zeile hinzu, mit „+ Neuer Artikel …“ legst du einen gleich an. Ohne Verkaufspreis nimmt Layra den Vorschlag.
3. Der **Anteil** sagt, welcher Teil des Drucks auf den Artikel entfällt. Danach teilt Layra Filament, Druckzeit und Kosten auf. Lässt du das Feld leer, rechnet Layra ihn aus dem Filament der Artikel aus. Ist das nicht bekannt, zählt jedes Stück gleich viel. Bei sehr verschieden großen Teilen trägst du den Anteil besser selbst ein, zum Beispiel nach den Gramm im Slicer.
4. **Einlagern**.

Hat ein Artikel noch keine Kosten, bekommt er die aus seinem Anteil. Eigene Werte beim Artikel ändert Layra nicht.

- **Ändern**: Beim Druck steht jetzt **Aufteilung**. Was du dort einträgst, ersetzt die erste Buchung. Das gilt auch, wenn Layra den Druck vorher ganz einem Artikel zugerechnet hat. **Aufteilung aufheben** bucht alles wieder aus.
- **Beim nächsten Mal von selbst**: Druckst du dieselbe Datei noch einmal und dauert sie etwa gleich lang, bucht Layra sie wieder so ein. Das hängt am selben Schalter wie das Einlagern fertiger Drucke (Einstellungen → Automatik).
- **Druck für einen Auftrag**: Trag nur ein, was zusätzlich ins Lager kommt. Der Auftrag trägt die Kosten, die übrig bleiben.
- **Nicht aufteilen** lassen sich laufende und private Drucke, Drucke, die eine eigene Position in einem Auftrag sind, und Teildrucke eines Objekts.

### Varianten

Gibt es einen Artikel in mehreren Farben oder Größen, legst du ihn einmal an und gibst ihm Varianten, statt für jede Farbe einen eigenen Artikel anzulegen.

1. Öffne den Artikel und klicke unter **Varianten** auf **+ Variante**.
2. Unter **Unterscheiden sich in** steht, worin sich die Varianten unterscheiden, zum Beispiel `Farbe`. Bei zwei Merkmalen schreibst du `Farbe, Größe`, dann bekommt jede Variante zwei Werte.
3. Trage für jede Variante den Wert ein (zum Beispiel „Rot“), dazu bei Bedarf:
   - **Preis**: leer heißt Verkaufspreis des Artikels. So kann eine Farbe teurer sein als die anderen.
   - **Auf Lager**: der Bestand dieser Variante.
   - **Bild**: eines der Bilder des Artikels, das diese Variante zeigt. Eigene Fotos stehen hier zur Auswahl, sobald du sie unten bei **Bilder** gewählt hast.
   - **3D-Modell**: wenn die Variante eine andere Druckdatei hat als der Artikel, zum Beispiel eine andere Größe (siehe unten).
4. Mit **↑** änderst du die Reihenfolge. Sie gilt auch für die Auswahl bei eBay und im Shop, das laufende Angebot bleibt dabei online.
5. **Speichern**.

**Varianten mit eigenem 3D-Modell**: Wähle in der Zeile der Variante ein Modell aus der Bibliothek oder mit **Datei …** eine neue Datei, sie kommt beim Speichern in die Bibliothek.

- Layra schätzt Gewicht, Druckzeit und Selbstkosten und trägt den Preisvorschlag ein, wenn noch kein Preis dasteht. Sonst übernimmst du ihn mit **Übernehmen**. Ein geslictes 3MF-Projekt bringt die genauen Werte mit.
- Als Bild nimmt Layra die **Vorschau des 3D-Modells**, wenn du nichts anderes wählst. Mit **✨ Bild erstellen** stellst du das Modell vor einen schönen Hintergrund, das Bild kommt zu den Bildern des Artikels und ist bei dieser Variante ausgewählt. Alle Bilder zusammen sind höchstens 12.
- **+ Modelle als Varianten …** macht aus mehreren Dateien auf einmal Varianten: Aus `Halter_Klein.stl` und `Halter_Gross.stl` werden Klein und Gross.
- Im Auftrag stehen Preis, Kosten und Modell der Variante. Nach ihrem ersten Druck ersetzt Layra die Schätzung durch die echten Werte.

**Sets**: Willst du mehrere Stück zusammen günstiger verkaufen, klick bei der Variante auf **+ Set**. Hat der Artikel noch keine Varianten, nimm **+ Set** unter der Tabelle, dann wählt der Käufer zwischen `1 Stück` und `2 Stück`.

- **Stückzahl als eigene Auswahl**: Hat der Artikel schon ein Merkmal wie `Ventiltyp`, kommt beim ersten Set das Merkmal `Stückzahl` dazu. Der Käufer wählt dann erst das Ventil und danach `1 Stück` oder `2 Stück`. Nimmst du den Haken unter der Tabelle heraus, bleibt es bei einem Merkmal und das Set heißt zum Beispiel „RA-N, 2 Stück“. So ist es auch, wenn der Artikel schon bei eBay online ist. Dort kannst du den Haken selbst setzen. Nimmt eBay die zweite Auswahl im laufenden Angebot nicht an, bleibt es mit der alten online und Layra sagt dir, was zu tun ist.
- Mit zwei Merkmalen wechselt eBay das Bild nur beim **ersten** Merkmal, für jede Kombination ein eigenes erlaubt eBay nicht. Zu jedem Wert stehen dort die Bilder aller Varianten mit diesem Wert hintereinander. Dein eigener Shop zeigt immer genau das Bild der gewählten Variante.
- Soll auch eBay zu jeder Variante genau ihr Bild zeigen, klick unter der Tabelle auf **Zu einer Auswahl zusammenlegen**. Aus `Modell, Farbe` wird `Ausführung`, aus „Hase“ und „Schwarz“ wird „Hase, Schwarz“. Preise, Bestand, Bilder und 3D-Modelle bleiben. Gilt erst mit **Speichern**. Layra versucht es zuerst im laufenden eBay-Angebot. Lehnt eBay das ab, fragt Layra, ob es ein neues einstellen soll. Das kann eine Gebühr kosten.
- Trag ein, aus wie vielen Stück das Set besteht, und was es kostet. Ohne Preis kostet es so viel wie die Stück einzeln.
- Ein Set hat **keinen eigenen Bestand**. Bei 5 Stück auf Lager gibt es zwei 2er-Sets. Wird eines verkauft, zieht Layra 2 Stück bei der einzelnen Variante ab, und die Mengen bei eBay folgen.
- Kosten, Eigenverpackung, Gewicht und die Stückzahl zum Drucken rechnet Layra aus dem Einzelstück.
- Im Auftrag steht das Set mit seinem Namen und Preis. Unter **Ware aus dem Lager holen** steht, wie viele Stück ins Paket gehören.
- Hast du ein Set bisher als normale Variante geführt, wähl dort bei **Bestand** „Set aus …“. Was davon auf Lager ist, zählt danach als einzelne Stück.
- Entfernst du die einzelne Variante, gehen ihre Sets mit.
- Bei eBay kommt das Set als weitere Auswahl in das laufende Angebot. Nur wenn das Angebot bisher gar keine Auswahl hatte, braucht es ein neues, Layra fragt dann vorher.

Hat ein Artikel Varianten, gilt:

- Der Bestand des Artikels ist die Summe seiner Varianten. Das Feld **Auf Lager** oben ist dann gesperrt. In der Artikelliste und im Inventar steht unter dem Namen, wie viele von jeder Variante da sind.
- **+** und **−** im Inventar und in der Artikelliste fragen, welche Variante. Auch **Ins Inventar** bei einem Druck fragt nach der Variante.
- Im Auftrag wählst du unter **+ Artikel …** direkt die Variante. Die Position heißt dann zum Beispiel „Vase“ mit „Farbe: Rot“ darunter und hat den Preis der Variante.
- Mit **×** entfernst du eine Variante, ihr Bestand wird dabei ausgebucht. Trägst du sie mit demselben Wert wieder ein, ist es dieselbe wie vorher. Entfernst du alle Varianten, ist es wieder ein normaler Artikel.

Bei eBay wird aus einem Artikel mit Varianten **ein Angebot mit Auswahl**: der Käufer wählt die Farbe, sieht ihren Preis und ihr Bild. Mehr dazu unter „Artikel bei eBay anbieten“.

### Versandarten

Unter **Artikel → Versandarten** legst du fest, wie du verschickst und was es kostet, zum Beispiel „DHL Paket“ für 5,49 € oder „Großbrief“ für 1,80 €.

- **Name**: steht als zweite Zeile unter „Versand“ auf Angebot und Rechnung.
- **Preis für Käufer**: 0 € heißt kostenloser Versand.
- **Porto, deine Kosten**: was dich der Versand kostet, nur für die Gewinnübersicht.
- **Höchstgewicht** und **Höchstmaß**: was die Versandart höchstens nimmt, mit Verpackung. Bei Päckchen und Paketen von DHL erkennt Layra die Grenzen am Namen, zum Beispiel „DHL Paket 2 kg“. Dann kannst du die Felder leer lassen.
- **Vorlage**: füllt eine neue Versandart mit Preis und Grenzen von DHL aus (Online-Preise von 2027). Ein Päckchen M nimmt DHL nur noch bis 1 kg.
- **↑** und **↓** ändern die Reihenfolge in den Auswahllisten. **Archiviert** blendet eine Versandart aus, ohne sie zu löschen. Löschen geht erst, wenn kein Artikel sie mehr nutzt.

**Layra wählt die Versandart selbst**, sobald es Größe und Gewicht kennt: bei Shop-Anfragen, bei neuen Artikeln und noch einmal im Schritt **Angebot senden**, wenn die Druckdatei mehr wiegt als geschätzt. Genommen wird die günstigste, in die das Paket passt. Leg deshalb mehrere an, zum Beispiel DHL Päckchen M, Paket 2 kg und Paket 5 kg. Passt keine, nennt Layra das passende Porto von DHL, und **Anlegen und nehmen** macht daraus eine neue Versandart. Der Käufer zahlt dann genau das Porto, ändern kannst du das hier jederzeit.

Das Gewicht kommt aus der Druckdatei, die Größe aus dem 3D-Modell, Karton und Polster schätzt Layra dazu. Es ist ein Anhaltspunkt: Bist du nahe an einer Grenze, wieg das fertige Paket nach.

Ist eBay verbunden, kommen dazu:

- **Versandrichtlinie**: Standard ist „Layra legt sie an“. Layra legt bei eBay eine Versandrichtlinie „Layra: Name“ an, sobald ein Artikel sie braucht. Du kannst stattdessen eine deiner eigenen eBay-Versandrichtlinien wählen, dann übernimmt das Fenster deren Werte. In beiden Fällen gleicht Layra Preis, Versandservice, Preis je weiteres Stück und Tage mit eBay ab. Änderungen gelten bei eBay für alle Angebote mit dieser Versandart.
- **Versandservice bei eBay**: zum Beispiel DHL Paket oder Deutsche Post Brief Groß. Layra lädt die Liste von eBay und schlägt bei einer neuen Versandart den Service vor, der zum Namen passt. Passt keiner, wählst du ihn selbst.
- **Je weiteres Stück**: kauft jemand mehrere Stück, zahlt er für jedes weitere diesen Betrag. 0 € heißt, der Versand wird nur einmal berechnet.
- **Versand innerhalb**: Tage bis zum Versand (eBay-Bearbeitungszeit).

Die Spalte **eBay** zeigt, ob beide Seiten übereinstimmen. Artikel und Aufträge ohne Versandart nutzen bei eBay die Standard-Versandrichtlinie aus Einstellungen → eBay.

#### Mit eBay abgleichen

Der Knopf **Mit eBay abgleichen** (unter Versandarten und unter Einstellungen → eBay) stellt Layra und dein eBay-Konto nebeneinander:

- **Nur eine Seite geändert**: Die andere übernimmt es von selbst, spätestens nach 10 Minuten. Speicherst du in Layra, geht es sofort zu eBay. Ein neuer Preis von eBay gilt in Layra auch für die Preisschätzung im Shop. Dein Porto änderst du selbst.
- **Beide Seiten geändert oder noch nie verglichen**: Layra ändert nichts und fragt dich. Du wählst **eBay gilt** oder **Layra gilt**. Bis dahin steht bei der Versandart „bitte entscheiden“.
- **Noch nicht bei eBay**: Gibt es dort schon eine passende Richtlinie, schlägt Layra sie vor. Mit **Übernehmen** gehört sie zur Versandart, geändert wird dabei noch nichts. Sonst legt Layra bei Bedarf eine neue an. Neben eine Richtlinie mit demselben Namen legt Layra keine zweite.
- **Nur bei eBay**: Mit dem Haken wird aus der Richtlinie eine neue Versandart. Als Porto trägt Layra den Preis für den Käufer ein, prüf das kurz.
- **Zahlung und Rücknahme** stehen nur bei eBay. Layra zeigt sie an, und **Ändern** ändert sie direkt dort: Rückgabefrist, wer den Rückversand zahlt und ob der Käufer sofort bezahlen muss. Gibt es bei eBay nur eine, wählt Layra sie beim Verbinden selbst aus.
- **Laufende Angebote**: Nutzt ein Angebot noch eine alte Richtlinie, stellt **Übernehmen** es um. Das Angebot bleibt dabei online.
- **Kategorien der Artikel**: zeigt für jeden Artikel die Kategorie und welche Pflichtmerkmale fehlen (nicht in der Sandbox).

Was Layra nicht kennt, zum Beispiel den Auslandsversand einer eigenen Richtlinie, bleibt bei eBay unverändert. Richtlinien ohne festen Preis nutzt Layra, gleicht sie aber nicht ab. Kann ein Angebot die Änderung nicht übernehmen, etwa kurz nach einem Verkauf, legt eBay selbst eine Kopie der alten Richtlinie dafür an. Meldet eBay fehlende Berechtigung, trenne die eBay-Verbindung und verbinde neu.

### Etiketten

Unter **Artikel → Etiketten** druckst du Etiketten mit deinem Logo, zum Beispiel als Siegel für die Verpackung. Das PDF ist für fertige Etikettenbögen gedacht, die du durch deinen normalen Drucker schickst.

- **Entwurf**: **Siegel** hat links Logo und Name, rechts QR-Code und Webseite. Die Mitte bleibt frei, dort läuft die Kante des Kartons durch. **Werbung** zeigt alles nebeneinander, **Schlicht** nur Logo und Name. Danach kannst du jeden Teil einzeln an- und abschalten, einen eigenen Text schreiben und Logogröße und Abstand zum Rand ändern. Änderungen speichert Layra von selbst.
- **Angaben**: Logo, Name, Zeile, Webseite und Anschrift kommen aus Einstellungen → Firma & Rechnung. Der QR-Code führt zu deiner Webseite oder zu dem Link, den du einträgst.
- **Etikettenbogen**: Der Bogen von TownStix (99,1 × 38,1 mm, 14 Stück) ist schon angelegt. Für andere Etiketten klickst du auf **+ Neuer Bogen** und trägst Größe, Spalten, Reihen, Ränder und Abstände von der Packung ein. Kennst du die Ränder nicht, hilft **Ränder mittig setzen**.
- **Angebrochener Bogen**: Klick in der Vorschau auf das erste freie Etikett. Bei **Anzahl** steht, wie viele du brauchst. Leer heißt, bis der Bogen voll ist.

**So passt der Druck:** Mach zuerst einen **Testdruck** auf normales Papier. Er zeigt auch die Umrisse der Etiketten. Halte ihn mit dem Etikettenbogen gegen das Licht. Wähle beim Drucken **Tatsächliche Größe** bzw. 100 %, nicht „An Seite anpassen“. Ist trotzdem alles gleich verschoben, trag die Abweichung unter **Maße ändern** als **Versatz** ein.

### Produktetiketten

Produktetiketten sind klein und kommen auf jedes gedruckte Teil. Darauf stehen der Name, Farbe und Material, eine Nummer, dein Logo, deine Firma mit Anschrift und deine E-Mail. Der Bogen Avery Zweckform L7872 (35,6 × 16,9 mm, 80 Stück) ist schon angelegt.

Du öffnest sie an vier Stellen:

- **Drucke**: **Etikett** beim Druck. Hakst du mehrere Drucke an, kommen mit **Etiketten** alle auf einen Bogen. Name und Stückzahl nimmt Layra aus dem, was ins Inventar gebucht ist, sonst aus dem Auftrag, sonst aus dem Dateinamen.
- **Artikel**: **Etikett** in der Zeile. Bei Varianten bekommt jede ein eigenes, setz die Anzahl auf 0, wenn du eine nicht brauchst.
- **Auftrag**: **Produktetiketten** im Schritt **Kontrollieren und verpacken**, für jedes bestellte Stück eins. Die Nummern sind dieselben wie auf dem Lieferschein.
- **Artikel → Etiketten → Produktetiketten**: leer, zum Selbstschreiben.

**Farbe und Material** nimmt Layra von der Spule, mit der gedruckt wurde. Ist keine zugeordnet, zählt, was der Drucker meldet oder im Dateinamen steht. Beim Artikel gilt der letzte Druck, der ins Inventar ging, sonst die Kalkulation.

Alles kannst du vor dem Drucken ändern. **Stelle auf dem Bogen** zeigt, wo gedruckt wird: Klick auf das Etikett, bei dem es losgehen soll. Nach **PDF zum Drucken** merkt sich Layra die bedruckten Stellen und lässt sie beim nächsten Mal aus. Hat der Druck nicht geklappt, gibt ein Klick auf die Stelle sie wieder frei. **Neuer Bogen** gibt alle frei. Der **Testdruck** auf normales Papier verbraucht keine Stelle.

Die Anschrift und eine Nummer auf dem Produkt verlangt die EU-Verordnung zur Produktsicherheit, darum sind beide eingeschaltet. Ein QR-Code allein reicht dafür nicht.

### Lagerbestand fertiger Teile

Hast du Teile schon gedruckt, trägst du sie beim Artikel unter **Auf Lager** ein, dazu optional den **Lagerort**. In der Artikelliste buchst du mit **+** ein Stück ein und mit **−** eines aus. Ist der Artikel bei eBay eingestellt, geht jede Änderung sofort zu eBay.

Den Rest bucht Layra: Verkäufe bei eBay und Etsy gehen mit der Bestellung vom Bestand ab. Bei deinen eigenen Aufträgen gehen die Artikel ab, sobald du im Schritt **Ware aus dem Lager holen** auf **Geholt** klickst, spätestens wenn der Auftrag fertig ist. Nimmst du den Schritt zurück, kommen sie wieder dazu. Stornierst du den Auftrag, fragt Layra, ob die Ware wieder im Lager liegt.

### Artikel bei eBay anbieten

Ist eBay verbunden (Einstellungen → eBay), hat jeder Artikel unten den Haken **Bei eBay anbieten**. Damit verwaltest du deine eBay-Angebote komplett in Layra:

- **Beim Speichern**: Mit **online stellen** ist der Artikel gleich bei eBay zu kaufen. Mit **als Entwurf zu eBay laden und später aktivieren** lädt Layra Texte, Bilder und Preis schon hoch, veröffentlicht das Angebot aber nicht. Käufer und dein Shop sehen einen Entwurf nicht, und Preis, Kategorie oder Bestand dürfen noch fehlen. In der Artikelliste steht dann **eBay Entwurf** und darunter **Aktivieren**. Fehlt beim Aktivieren noch etwas, sagt Layra was, und der Artikel bleibt ein Entwurf. Ist nichts auf Lager, geht er online, sobald du etwas einbuchst. Nimmst du den Haken **Bei eBay anbieten** wieder weg, löscht Layra den Entwurf bei eBay. Du findest den Entwurf nur in Layra, nicht unter den Entwürfen im Verkäufer-Cockpit von eBay.
- **Bestand**: eBay bietet so viele Stück an, wie unter **Auf Lager** stehen.
- **Auch ohne Vorrat anbieten**: Der Artikel bleibt kaufbar, auch wenn nichts da ist, und zwar immer mit der eingestellten Stückzahl (bei Varianten jede für sich). Kauft jemand mehr, als auf Lager liegt, steht der Auftrag unter **Zu tun** zum Drucken. Der Käufer sieht bei eBay die Bearbeitungszeit deiner Versandart, plane den Druck dort ein (siehe Versandarten).
- **eBay-Titel** (leer = Name, höchstens 80 Zeichen) und **eBay-Beschreibung** (leer = Details). Für die Beschreibung gibt es einen kleinen Editor, siehe **Beschreibung gestalten** weiter unten.
- **Kategorie**: Bei einem neuen Artikel übernimmt Layra die Kategorie, die eBay zum Namen vorschlägt, und zeigt darunter bis zu drei andere. Prüf sie kurz. Zum Ändern klickst du ins Feld und tippst einen Suchbegriff wie „Kabelhalter“ oder die Nummer einer Kategorie. **×** leert das Feld, dann gilt die Kategorie aus den Einstellungen. Bei bestehenden Artikeln ändert Layra die Kategorie nie von selbst.
- **Artikelmerkmale**: Layra fragt eBay, welche Merkmale die Kategorie verlangt und nach welchen Käufer filtern, und zeigt dafür Felder. **Pflicht** heißt: Ohne diese Angabe stellt eBay den Artikel nicht ein. Was Layra selbst weiß, steht schon da und ist blau hinterlegt: Material und Farbe aus der Druckdatei oder den Details, Herstellungsland, 3D-Druck als Verfahren und Werte, die im Namen vorkommen. Sieh sie kurz durch. Eine graue Vorgabe wie „Markenlos“ kommt aus den Einstellungen. Bei Feldern mit mehreren Werten trennst du sie mit `|`. Unter **Weitere Merkmale** stehen die übrigen Felder und Platz für eigene Merkmale, eins pro Zeile, zum Beispiel `Maße: 10 × 6 cm`.
- **Bilder** stehen bei jedem Artikel (auch ohne eBay): bis zu 12 Fotos (JPG, PNG, WebP, mindestens 500 px). Das erste ist das Titelbild. Mit **←** und **→** änderst du die Reihenfolge, **★** macht ein Bild zum Titelbild, **×** löscht es. Neue Bilder lädt Layra hoch, sobald du sie gewählt hast. Sie sind gleich zu sehen und lassen sich sortieren und Varianten zuordnen, auch ohne zu speichern. Zu eBay gehen sie beim Speichern, sonst nach spätestens 10 Minuten. Reihenfolge und Löschen gelten sofort und gehen gleich zu eBay. Bei einem neuen Artikel siehst du die Bilder auch sofort, hochgeladen werden sie mit dem ersten Speichern. Ohne Bild nimmt eBay die Vorschau des 3D-Modells (siehe nächster Punkt) oder dein Logo.
- **Varianten**: Hat der Artikel Varianten, stellt Layra ihn als ein Angebot mit Auswahl ein. Jede Variante hat dort ihren eigenen Preis, Bestand und, wenn du eines zugeordnet hast, ihr eigenes Bild. Hat jede Variante ihr eigenes Bild, zeigt eBay es bei der Auswahl, und die übrigen Bilder stehen einmal beim Angebot. Haben nur einige Varianten ein Bild oder alle dasselbe, stehen alle Bilder einmal beim Angebot. Das Titelbild steht immer vorn. Nimm dafür am besten eines, das keiner Variante zugeordnet ist, sonst zeigt eBay es zweimal. Titel, Beschreibung, Versandart und die übrigen Merkmale gelten für alle. Das Merkmal, in dem sich die Varianten unterscheiden (zum Beispiel `Farbe`), setzt Layra pro Variante, ein gleichnamiges Artikelmerkmal gilt dann nicht. Varianten kannst du ändern, hinzufügen und austauschen, das laufende Angebot bleibt dabei online. Benennst du eine Variante um, tauscht Layra sie dort gegen eine mit dem neuen Namen, denn umbenennen lässt eBay sie nicht. Eine Variante ohne Bestand kommt erst mit ihrem ersten Stück ins Angebot, und ein neuer Preis gilt bei eBay erst, wenn wieder Stück da sind. Was schon jemand gekauft hat, lässt eBay nicht mehr aus dem Angebot entfernen und nicht umbenennen: Entfernst du so eine Variante in Layra, steht sie bei eBay ausgegraut ohne Stück. Statt sie umzubenennen, legst du eine neue an. Ein neues Angebot (neue eBay-Nummer) braucht es nur, wenn ein Artikel, der schon bei eBay ist, zum ersten Mal Varianten bekommt, wenn du alle entfernst oder wenn alle Varianten neu sind und sich in etwas anderem unterscheiden als vorher. Layra fragt dich dann vor dem Speichern, denn ein neues Angebot kann eine Gebühr kosten. Der Shop zeigt Angebote mit Auswahl automatisch mit Auswahlfeld an.
- **3D-Modell**: Mit **Modell wählen …** hängst du die Druckdatei an den Artikel (STL, 3MF, OBJ oder AMF), mit **oder aus Bibliothek …** nimmst du ein Modell aus der Modell-Bibliothek. Beim Speichern zeichnet Layra daraus ein Vorschaubild (1000 × 1000 px, schräg von vorne oben, rein weißer Hintergrund wie bei Produktfotos für eBay). Die Farben kommen aus der Datei: bei 3MF aus Bambu Studio, Orca Slicer oder PrusaSlicer die Filamentfarben je Objekt, Teil und bemalter Fläche, sonst die Materialfarben der 3MF; AMF-Materialien und OBJ-Farben ebenso. Eine STL hat keine Farben und erscheint grau. Solange der Artikel keine eigenen Bilder hat, ist diese Vorschau sein Bild: in der Artikelliste, bei eBay und damit im Shop. Sobald du Fotos hochlädst, nimmt Layra nur noch die Fotos. Willst du die Vorschau trotzdem dabeihaben, setz beim Modell den Haken **Auch neben Fotos zeigen**: Dann steht sie bei eBay und Etsy als weiteres Bild hinter deinen Fotos. Der Haken ist anfangs aus, bestehende Angebote ändern sich also erst, wenn du ihn setzt und speicherst. **×** entfernt das Modell, ein Klick auf den Dateinamen lädt es herunter.

### Beschreibung gestalten

Der Editor steht im Artikel unter **eBay-Beschreibung**. Du schreibst wie in einem Textprogramm und formatierst mit der Leiste darüber:

- **Überschrift**, **Fett**, **Liste** und **Hinweis** (farbig hervorgehoben). Noch einmal geklickt, wird wieder normaler Text daraus.
- **1. Schritte** nummeriert eine Anleitung. Mit der Eingabetaste kommt der nächste Schritt.
- **Bild** setzt ein Foto dorthin, wo der Cursor steht, in einer Anleitung also zum passenden Schritt. Du kannst Fotos auch hineinziehen oder einfügen. Layra verkleinert sie selbst. Klickst du ein Bild an, machst du es kleiner (dann passen zwei nebeneinander) oder entfernst es. Diese Bilder zählen nicht zu den 12 Artikelbildern.
- **+ Baustein** fügt eine Montageanleitung, Eckdaten, den Lieferumfang oder einen Hinweis zum Ausfüllen ein.
- **Vorschau** zeigt die Beschreibung so, wie Layra sie an eBay schickt, mit **Handy** in der Breite eines Telefons.

Das Aussehen ist bei allen Artikeln gleich: oben dein Logo mit dem Firmennamen, dann der Text, darunter ein kurzer Abschnitt **Über uns**, am Ende der Hinweis zu § 19 UStG und dein Firmenname. Steht in jeder Zeile einer Liste „Name: Wert“, zum Beispiel `Material: PETG`, macht Layra daraus eine Tabelle. Farbe, Logo und den Text „Über uns“ änderst du unter Einstellungen → eBay. Laufende Angebote bekommen das neue Aussehen, wenn du den Artikel das nächste Mal speicherst.

Der Shop zeigt dieselbe Beschreibung mit Bildern in seinem eigenen Aussehen. Etsy kennt nur Text, dort fehlen die Bilder.

eBay löscht Bilder, die nur in der Beschreibung stehen, nach etwa 30 Tagen. Layra lädt sie deshalb rechtzeitig neu hoch und aktualisiert das laufende Angebot. Dafür muss Layra laufen und mit eBay verbunden sein.

### Artikel nur auf Anfrage

Für kleine Artikel, die nicht dauerhaft bei eBay stehen sollen, setzt du im Artikel den Haken **Nur auf Anfrage im Shop anbieten**. Dann kostet der Artikel keine Angebotsgebühr, solange niemand danach fragt:

- **Im Shop** steht er mit Bildern, Beschreibung, Preis und Varianten wie jeder andere. Statt des Links zu eBay gibt es dort **Artikel anfragen**. Der Shop holt neue und geänderte Artikel alle 30 Minuten.
- **Pflicht** sind ein Preis und eine Versandart. Kategorie und Artikelmerkmale für eBay kannst du schon ausfüllen, gebraucht werden sie erst bei der ersten Anfrage.
- **Fragt jemand an**, siehst du die Anfrage unter **Aufträge** (siehe Shop-Anfragen). Erst mit deiner Bestätigung stellt Layra den Artikel bei eBay ein. Ein Auftrag entsteht dabei nicht, der kommt wie bei jedem Artikel mit dem Kauf.
- **Wunschfarbe**: Haben die Varianten ein Merkmal wie `Farbe`, kann der Kunde im Shop auch eine andere Farbe anfragen und muss sie dann in der Nachricht beschreiben.
- **Danach bleibt er höchstens 28 Tage bei eBay**, denn die Angebotsgebühr für den Monat ist dann schon bezahlt. In dieser Zeit kann ihn im Shop jeder direkt kaufen. Layra beendet das Angebot, bevor eBay es verlängert und noch einmal berechnet. Danach steht im Shop wieder **Artikel anfragen**. Dafür muss Layra laufen: Ist es zu diesem Zeitpunkt aus, holt es das Beenden beim nächsten Start nach.
- **Stand der Artikel schon dauerhaft bei eBay**, bleibt er nach dem Umstellen noch bis zum Ende des bezahlten Monats.

In der Artikelliste steht **auf Anfrage**, solange der Artikel nur im Shop ist, und **bis TT.MM.**, solange er bei eBay läuft.

### Gebühren-Vorschau

Ist eBay oder Etsy verbunden (oder der Haken **Bei Etsy anbieten** gesetzt), zeigt das Artikel-Fenster unter der Versandart, was pro Stück übrig bleibt: für den Direktverkauf (Shop, Auftrag), für Etsy und für eBay jeweils mit dem, was der Kunde zahlt (Preis + Versand der Versandart), den geschätzten Gebühren, dem Porto der Versandart und den Herstellungskosten. Die Zahlen ändern sich beim Tippen. Unter der Etsy-Zeile steht, woraus sich die Gebühren zusammensetzen (Transaktion, Zahlungsabwicklung, Einstellgebühr, USt auf die Etsy-Gebühren), unter der eBay-Zeile Provision und Fixgebühr. Gerechnet wird mit den Werten aus Einstellungen → Etsy und → eBay. Hat der Artikel Varianten, zählen Preis und Kosten der Variante, bei mehreren wählst du über der Tabelle aus, welche. In der Artikelliste stehen dann Preis, Kosten und Gewinn von der günstigsten bis zur teuersten Variante.

Zur Etsy-Einstellgebühr: Sie wird beim Einstellen fällig. Bietest du mehrere Stück an, verlängert Etsy das Angebot nach jedem Verkauf automatisch für weitere 0,20 USD. Unterm Strich kostet so jedes verkaufte Stück einmal die Einstellgebühr, deshalb rechnet Layra sie je Stück.

### Artikel bei Etsy anbieten

Ist Etsy verbunden (Einstellungen → Etsy), hat jeder Artikel unten den Haken **Bei Etsy anbieten**. Beim Speichern legt Layra das Angebot in deinem Etsy-Shop an und schaltet es online, danach hält Layra es aktuell:

- **Bestand und Preis**: Etsy bietet so viele Stück an, wie unter **Auf Lager** stehen. Bei Bestand 0 deaktiviert Layra das Angebot (**Etsy ausverkauft**), mit neuem Bestand ist es wieder online. Das Wiederaktivieren kostet bei Etsy die Einstellgebühr.
- **Etsy-Titel** (höchstens 140 Zeichen) und **Etsy-Beschreibung**: leer nimmt Layra den eBay-Titel und die eBay-Beschreibung, sonst Name und Details. Etsy zeigt nur Text: Zeilen mit `## ` werden normale Zeilen, `- ` wird zu „•“. Unten hängt Layra wie bei eBay den Hinweis zu § 19 UStG und deinen Firmennamen an.
- **Tags**: mit Komma getrennt, zusammen mit den Tags aus den Einstellungen höchstens 13, je höchstens 20 Zeichen. Etsy sucht stark über die Tags, nimm Wörter, nach denen Käufer suchen.
- **Kategorie-Nr.** und **Versandprofil-Nr.**: leer = aus den Einstellungen.
- **Bilder**: die ersten 10 Bilder des Artikels, ohne Bilder die Vorschau des 3D-Modells oder dein Logo. Reihenfolge, neue und gelöschte Bilder gleicht Layra ab.
- **Varianten**: werden bei Etsy zu einer Auswahl (z. B. Farbe) mit eigenem Preis, Bestand und eigener Artikelnummer. Etsy erlaubt höchstens zwei Merkmale (z. B. „Farbe, Größe“). Kombinationen, die es in Layra nicht gibt (z. B. Rot in M), schaltet Layra bei Etsy aus.
- **Beenden**: Haken weg, Artikel **archivieren** oder **löschen** deaktiviert das Etsy-Angebot. Es bleibt in deinem Shop-Manager unter „Inaktiv“.

Layra ist bei Etsy die führende Seite: Änderungen machst du in Layra, nicht bei Etsy, sonst überschreibt Layra sie beim nächsten Speichern. Deaktivierst du ein Angebot bei Etsy, übernimmt Layra das (**Etsy beendet**), bis du den Artikel wieder speicherst. Klappt etwas nicht, steht die Meldung beim Artikel (rotes „Etsy Fehler“), und Layra versucht es alle 10 Minuten wieder. Auch Bestandsänderungen durch eBay-Verkäufe gehen so spätestens nach 10 Minuten zu Etsy.

Deine Webseite (Shop) zeigt alle Artikel, die Layra bei Etsy online hält, mit Bildern, Beschreibung, Preis und Varianten. Gekauft wird über den Link auf Etsy. Der Shop holt sie alle 30 Minuten über seinen API-Token, ausverkaufte oder beendete Angebote verschwinden dort beim nächsten Abgleich.

Angebote, die du früher direkt bei Etsy angelegt hast, sieht Layra nicht. Lege sie in Layra an und lösche das alte Angebot bei Etsy.

### Texte mit KI erstellen

Ist unter **Einstellungen → KI-Texte und Bilder** ein Anbieter eingerichtet, füllt Layra die eBay-Felder auf Knopfdruck aus:

- **✨ Mit KI ausfüllen** (über den eBay-Feldern) schreibt **eBay-Titel** und **eBay-Beschreibung**, dazu die **Details**, wenn noch keine da sind. Hast du die Kategorie nicht selbst gewählt, sucht die KI eine passende aus den Vorschlägen von eBay aus. Danach füllt sie die Artikelmerkmale dieser Kategorie aus. Grundlage sind Name, Details, die bisherigen eBay-Texte und, wenn eingeschaltet, bis zu vier Bilder, auch noch nicht gespeicherte. Ohne Bilder nimmt sie die Vorschau des 3D-Modells.
- Ins Feld **Wünsche** kannst du für diesen einen Text etwas mitgeben, zum Beispiel „kürzer“ oder „für Modellbahner“.
- **✨ generieren** neben **Details** schreibt nur die kurze Detailzeile.
- Alles steht danach nur im Formular. Prüfe es, ändere, was nicht stimmt, und klicke erst dann **Speichern**. **Rückgängig** holt die vorherigen Texte, Merkmale und die Kategorie zurück.

Die KI erfindet keine Maße oder Gewichte, sie lässt fehlende Angaben weg. Trage Maße deshalb in die Details ein, wenn sie in der Beschreibung stehen sollen.

Beim **Speichern** stellt Layra den Artikel ein oder aktualisiert das laufende Angebot sofort: Preis, Titel, Beschreibung, Bilder und Bestand. In der Liste zeigt die Spalte **eBay**, ob das Angebot online ist (Klick öffnet es) und wie oft verkauft wurde.

### Bilder mit neuem Hintergrund

**✨ Bild mit neuem Hintergrund** im Artikel stellt ein Foto oder das 3D-Modell vor einen anderen Hintergrund. Das Objekt selbst bleibt dabei, wie es ist: Layra schneidet es aus und legt es unverändert vor den neuen Hintergrund. Die KI erzeugt nur die leere Szene dahinter. Erst mit **Als echtes Foto** (Schritt 4) bekommt sie das ganze Bild und zeichnet auch das Objekt neu.

1. **Objekt**: Wähle eines der Bilder des Artikels, das 3D-Modell oder **Anderes Foto …**.
   - Bei einem Foto erkennt Layra das Objekt von selbst. Fehlt etwas oder ist zu viel dabei, malst du es mit **Zurückholen** oder **Wegradieren** im Bild nach. Am besten klappt es mit einem Foto, auf dem das Objekt ganz zu sehen ist und sich vom Untergrund abhebt.
   - Das 3D-Modell kannst du **drehen**, von weiter oben oder unten zeigen und mit **Kippen** auf eine andere Seite stellen.
   - **Farben**: Bei einer 3MF übernimmt Layra die Filamentfarben der Datei und zeigt jedes Objekt und jedes Teil in einer Liste, auch aufgemalte Farben. Ein Klick auf eine Farbe ändert nur dieses Teil, mit **Teile mit demselben Filament zusammen ändern** alle, die im Slicer dasselbe Filament haben. Nennt die Datei keine Farben, zeigt Layra verschiedene Filamente in Beispielfarben, die du anpasst. Eine STL hat nur ein Teil. Die Datei selbst ändert sich nicht.
2. **Hintergrund**: Weiß, Hellgrau, Sand und Dunkel sind sofort da und kosten nichts. Für eine Szene nimmst du einen Vorschlag wie **Holztisch** oder beschreibst sie selbst und klickst **✨ Hintergrund erzeugen**. Das dauert bis zu zwei Minuten und kostet bei OpenAI etwa 5 Cent. Erzeugte Hintergründe bleiben zur Auswahl, bis du Layra neu lädst, auch für andere Artikel.
3. **Feinschliff**: Zieh das Objekt im Bild an die richtige Stelle, stell **Größe** und **Schatten** ein.
4. **Als echtes Foto** (wenn du magst): **✨ Als Foto überarbeiten** schickt das fertige Bild samt Objekt an die KI, die daraus ein Foto des gedruckten Teils macht, mit echtem Licht und feinen Schichtlinien. Bei einem 3D-Modell wählst du dazu, ob das Filament **matt**, **seidig** oder **glänzend** ist. Mit **Original** und **Foto** schaltest du zum Vergleichen hin und her. Übernommen oder heruntergeladen wird das Bild, das du gerade siehst. Kostet etwa 5 bis 10 Cent je Versuch.
5. **Zum Artikel hinzufügen** legt das Bild (1600 × 1600 px) zu den Bildern des Artikels. **Herunterladen** speichert es als Datei.

Bei einem Modell in der Bibliothek macht **✨ Bild erstellen** dasselbe, auch ohne Artikel.

Beim Foto soll die KI Form, Farben und Muster beibehalten und das Teil wie gedruckten Kunststoff zeigen, ein Strickmuster also nicht als echte Wolle. Kleine Abweichungen kommen trotzdem vor. Vergleiche deshalb Details wie Augen, Schrift und Löcher, bevor du das Bild nimmst. Weicht der Umriss ab, weist Layra darauf hin.

Den Blick von oben stellst du am besten vor dem Erzeugen ein, die KI richtet die Szene danach aus. Für das Titelbild empfiehlt eBay einen neutralen, am besten weißen Hintergrund, Szenen passen gut als weitere Bilder. Das Bild muss den Artikel zeigen, wie er ist: Nimm die richtige Farbe, und zeig neben einem Bild aus dem 3D-Modell möglichst auch ein echtes Foto, auf dem man die Schichtlinien sieht.

### Abgleich mit eBay

Layra und eBay bleiben in beide Richtungen auf demselben Stand:

- **Layra → eBay**: Jede Änderung (Preis, Texte, Bilder, Bestand, archivieren) geht beim Speichern sofort zu eBay. Klappt das nicht (eBay nicht erreichbar, Anmeldung abgelaufen), versucht Layra es alle 10 Minuten wieder, bis es klappt.
- **eBay → Layra**: Alle 10 Minuten (und wenn du die Artikel öffnest) liest Layra jedes Angebot zurück. Menge, Preis, Titel, Beschreibung und Bilder übernimmt Layra, wenn sie auf eBay geändert wurden, seit Layra sie zuletzt geschickt hat. Neue Bilder von eBay lädt Layra herunter.

Hinweis: Angebote, die Layra über die eBay-Schnittstelle einstellt, lassen sich auf eBay selbst nur eingeschränkt bearbeiten. Ändere sie am besten in Layra.

- **Verkäufe**: Layra fragt alle 10 Minuten bei eBay nach (und wenn du die Artikel öffnest) und zieht verkaufte Stück vom Bestand ab, bei Varianten von der gekauften Variante. In der eBay-Bestellung steht die Variante unter dem Artikelnamen. Bei Bestand 0 steht der Artikel auf **ausverkauft**, das Angebot läuft mit 0 Stück weiter. Buchst du neue Stück ein, ist er wieder kaufbar. Dafür muss bei eBay in den Verkaufseinstellungen **Angebote bleiben aktiv, wenn der Artikel nicht mehr vorrätig ist** eingeschaltet sein. Sonst beendet eBay das Angebot beim letzten Verkauf, und Layra stellt es mit neuem Bestand neu ein, was wieder eine Gebühr kosten kann. Auch mit der Einstellung beendet eBay ein Angebot, das 180 Tage lang auf 0 steht. Hast du das Angebot bei eBay von Hand beendet, bleibt es beendet. Beim nächsten Speichern fragt Layra, ob es neu eingestellt werden soll.
- **Beenden**: Haken **Bei eBay anbieten** weg, Artikel **archivieren** oder **löschen** beendet das Angebot, Layra fragt vorher nach. Beim Bearbeiten beendet Layra ein laufendes Angebot sonst nie von sich aus.
- Klappt etwas nicht, steht die eBay-Meldung beim Artikel (rotes „eBay Fehler“, Text im Bearbeiten-Fenster). Der Artikel selbst ist trotzdem gespeichert.

Angebote, die du früher direkt auf eBay eingestellt hast, sieht Layra nicht. Lege sie in Layra neu an und beende das alte Angebot auf eBay.

## Aufträge

Ein Auftrag sammelt alles, was ein Kunde bekommt, und wird am Ende zur Rechnung.

### Zu tun

Oben auf der Seite **Aufträge** und auf der Seite **Drucker** steht, was gerade auf dich wartet: der nächste Schritt jedes Auftrags, der Kunde und, wenn es eine Frist gibt, bis wann. Ein Klick öffnet den Auftrag an der richtigen Stelle. **Geholt**, **Verpackt**, **Abgegeben** und **Geld ist da** hakst du gleich in der Liste ab. Überfälliges, fehlgeschlagene Drucke und Stornowünsche stehen vorn. Was auf den Kunden wartet oder gerade druckt, ist darunter eingeklappt. Die Zahl bei **Aufträge** in der Leiste zählt dasselbe. Sie wird rot, wenn etwas heute fällig oder schiefgegangen ist.

Die Frist kommt bei eBay-Bestellungen von eBay („Versand bis“), sonst rechnet Layra sie aus (Einstellungen → Automatik).

Auch Artikel stehen dort und auf der Seite **Artikel**, wenn sie dich brauchen: **Nachdrucken**, wenn der Mindestbestand unterschritten ist, **Druck einlagern**, wenn Layra die Variante nicht erkannt hat oder nicht weiß, ob ein Druck gelungen ist, und **eBay-Angebot prüfen**, wenn eBay etwas abgelehnt hat. Geht Verpackungsmaterial aus, steht dort **Nachkaufen**. Fehlt die Nennleistung der Bauraumheizung für ABS oder ASA, steht auch das dort.

Schreibt ein Kunde, steht bei seinem Auftrag **Kunde hat geschrieben**, bis du antwortest oder auf **Erledigt** klickst.

### Erinnerung per E-Mail

Damit nichts liegen bleibt, schickt dir Layra die Liste ab und zu als Mail, morgens ab 8 Uhr und höchstens einmal am Tag:

- Was bis morgen fällig, seit gestern überfällig oder schiefgegangen ist, meldet Layra am nächsten Morgen.
- Alles andere nennt Layra, wenn es 3 Tage offen ist, danach alle 3 Tage.
- Ist nichts offen, kommt keine Mail.

In der Mail steht zu jedem Punkt, was zu tun ist und bis wann, mit einem Link direkt zum Auftrag. Auch eine getrennte Verbindung (eBay, Etsy, Shop, Postfach, MQTT) oder ein fehlgeschlagenes Backup steht dort. Tage, Uhrzeit und den Schalter findest du unter Einstellungen → E-Mail. **Erinnerung jetzt schicken** probiert es gleich aus.

### Ablauf

Jeder Auftrag hat oben die Karte **Ablauf** mit allen Schritten von der Anfrage bis zum Paket. Der Schritt, der dran ist, ist aufgeklappt und hat gleich die passenden Knöpfe. Ein Klick auf einen anderen Schritt zeigt ihn an. Vieles hakt Layra selbst ab: das Angebot ist verschickt, der Kunde hat gekauft und bezahlt, der Druck ist fertig, das Paket ist gemeldet. Den Rest bestätigst du mit einem Klick, **Doch nicht erledigt** nimmt ihn zurück. Der Status des Auftrags geht dabei von selbst mit.

| Schritt | Was du tust | Was Layra tut |
| --- | --- | --- |
| Anfrage prüfen | Modell, Farbe und Nachricht ansehen, dann **Passt, weiter**, **Rückfrage stellen** oder **Absagen** | zeigt Vorschau, Größe und geschätzten Preis, hakt den Schritt ab, wenn du schon eine Druckdatei hineinziehst |
| Antwort des Kunden | **Antwort ist da** (nur nach einer Rückfrage) | wartet. Liest Layra dein Postfach, hakt es den Schritt selbst ab |
| Druckdatei einlesen | Modell slicen und die Druckdatei auf das Feld ziehen | trägt Druckzeit und Gramm je Filament ein, rechnet Kosten und Preis neu, prüft das Filament im Lager |
| Angebot senden | Preis prüfen, **Angebot senden** | wählt die Versandart, in die das Paket passt, stellt das Angebot bei eBay ein und schickt dem Kunden PDF und Link |
| Kunde kauft bei eBay | nichts. Kauft er nicht dort: **Kunde zahlt anders** | merkt den Kauf, erinnert den Kunden einmal, beendet das Angebot, wenn es abgelaufen ist |
| Bezahlung | nichts. Zahlt der Käufer nach vier Tagen nicht, kannst du den Kauf bei eBay abbrechen | sagt dir, wie lange die Zahlung schon offen ist |
| Rechnung | meist nichts, sonst **Rechnung schreiben** | schreibt sie, sobald bei eBay oder Etsy bezahlt ist, und schickt sie dem Kunden per E-Mail |
| Zahlungseingang | **Geld ist da**, oder **Trotzdem weiter**, wenn du nicht warten willst (nur wenn der Kunde nicht bei eBay oder Etsy zahlt) | nennt Betrag und Frist und meldet sich, wenn sie vorbei ist |
| Ware aus dem Lager holen | Teil holen, **Geholt**. Fehlt es: **Nicht da, stattdessen drucken** | zeigt den Lagerort |
| Drucken | Spule einlegen, Druck starten | nennt die passende Spule und wo sie steckt oder liegt, erkennt den Druck, setzt den Auftrag auf „in Arbeit“, meldet einen Fehldruck und übernimmt am Ende die echten Kosten |
| Kontrollieren und verpacken | Karton wählen, **Lieferschein, Rechnung und Infobrief drucken** und beilegen, dann **Verpackt** oder **Nicht in Ordnung, nochmal drucken** | schlägt einen passenden Karton vor, zieht das Material vom Bestand ab, schreibt den Infobrief, gibt alles in einem PDF aus, den Lieferschein mit den Herstellerangaben, und sagt Bescheid, wenn derselbe Käufer noch einen offenen Auftrag hat, der mit ins Paket kann |
| Versandlabel | Label bei eBay kaufen, PDF hineinziehen, drucken | nennt Größe und Gewicht des Pakets, bringt das Label auf deinen Etikettenbogen |
| Paket abgeben | **Versand melden** oder, wenn das Label von eBay ist, nur **Ist abgegeben**. Bei Aufträgen ohne eBay und Etsy dazu die Sendungsnummer eintragen | holt die Sendungsnummer von eBay und schickt sie dem Kunden |

Bei den wichtigen Schritten schreibt Layra dem Kunden von selbst eine E-Mail (siehe E-Mails).

Es stehen nur die Schritte da, die der Auftrag braucht: Ein Artikel aus dem Lager wird nicht gedruckt, ein Auftrag ohne Versand wird bereitgelegt und übergeben. Zwei Schritte kommen nur im Sonderfall: **Stornowunsch beantworten**, wenn der Käufer bei eBay um einen Abbruch bittet, und **Bestand nach Rückgabe**, wenn eine Bestellung storniert oder erstattet ist. Dort buchst du die Ware mit einem Klick zurück in den Bestand oder hakst ab, dass sie nicht zurückkommt.

### Druckdatei einlesen

Zieh die fertige Druckdatei in den Schritt **Druckdatei einlesen**. Layra liest G-Code (.gcode, .gco) aus Snapmaker Orca, Orca Slicer, Bambu Studio, PrusaSlicer und Cura und geslicte Projekte (.3mf, nach dem Slicen gespeichert). Übernommen werden Druckzeit, Gramm, Material und Farbe je Filament. Dazu sucht Layra die passenden Spulen im Lager, rechnet mit deren Preis die Kosten aus und schlägt den Verkaufspreis mit eBay-Gebühr vor.

- Verteilt sich der Auftrag auf mehrere Platten, zieh alle Dateien auf einmal hinein.
- Liegen weniger Teile auf der Platte, als bestellt sind, rechnet Layra mit mehreren Drucken. Stimmt die erkannte Anzahl nicht, ändere sie im Feld **Stück in der Datei**.
- Hat der Auftrag mehrere Positionen, ordnet Layra die Datei nach dem Namen zu. Ist das nicht eindeutig, fragt es nach, bei mehreren Dateien für jede einzeln.
- Kennt der Kunde schon einen Preis, weil das Angebot raus oder der Auftrag gekauft ist, ändert Layra nur noch die Kosten.
- Reicht eine Spule nicht, steht es als Warnung im Ablauf und unter **Zu tun**.

Von G-Code speichert Layra nur die Werte, weil die Dateien schnell über 100 MB groß sind. Geslicte Projekte bleiben ganz erhalten.

Ohne Druckdatei geht es mit **Ohne Druckdatei weiter** und dem geschätzten Preis weiter. Die Werte lassen sich über **Kalkulation öffnen** auch von Hand ändern. Hat der Auftrag mehrere Teile, steht der Knopf hinter jedem Teil, und im Schritt **Angebot senden** hat jedes Teil sein eigenes Preisfeld.

### Drucke und Aufträge

Lädst du eine 3D-Datei aus einem Auftrag herunter, steht eine kurze Kennung davor, zum Beispiel `A48213_Halter.stl` für den Auftrag A-20261225-48213. Der Slicer übernimmt den Namen in die Druckdatei, und Layra erkennt den Druck daran, sobald er startet: Er wird dem Auftrag zugeordnet, der Auftrag geht auf **in Arbeit**. Ohne Kennung sucht Layra nach dem Dateinamen unter den Dateien der offenen Aufträge und unter den Modellen bestellter Artikel, die gedruckt werden müssen. Ist es nicht eindeutig, ordnet Layra nichts zu.

Bestellte Artikel, die gedruckt werden müssen, kennt Layra schon: Im Schritt **Drucken** stehen Druckzeit, Filament und der Name der Druckdatei. Ergibt ein Druck mehr Stück, als bestellt sind, geht der Rest an den nächsten wartenden Auftrag oder ins Lager.

Im Schritt **Drucken** stehen alle Drucke des Auftrags. Mit **Lösen** nimmst du einen falschen heraus, unter **Druck von Hand zuordnen** wählst du einen anderen. Sind alle Drucke fertig, ersetzt Layra die geschätzten Kosten für Filament, Strom und Verschleiß durch die echten, Fehldrucke eingerechnet. Arbeitszeit und Extras aus der Kalkulation zählen weiter mit, und zwar einmal, auch wenn ein Teil mehrmals gedruckt wurde. Der Preis für den Kunden ändert sich dadurch nie, nur Kosten und Gewinn.

Besteht der Auftrag aus mehreren Teilen, bekommt jedes die Kosten seiner Drucke. Layra erkennt das Teil am Dateinamen. Klappt das nicht, wählst du es hinter dem Druck aus. Lagen mehrere Teile auf einer Platte, nimm **Mehrere zusammen**: Layra verteilt die Kosten auf die Teile ohne eigenen Druck, im Verhältnis der Schätzung. Fertig ist der Schritt, wenn jedes Teil gedruckt ist.

**Mehrere Drucke in einem Auftrag**: Hak sie unter **Drucke** an und klick auf **Zu Auftrag**, oder nimm im Auftrag **+ Mehrere Drucke …**. Dann wählst du:

- **Nur zuordnen**: Der Auftrag hat schon eine Position dafür. Preis und Positionen bleiben.
- **Jeden Druck als eigene Position**: für verschiedene Teile, jedes mit seinen Kosten und seinem Preisvorschlag.
- **Zusammen als eine Position**: für ein Objekt aus mehreren Teilen. Die Kosten sind die Summe.

Versand, Verpackung und eBay-Gebühren zählen je Auftrag nur einmal, egal wie viele Drucke dazugehören. Die eBay-Gebühr richtet sich nach der Summe des Auftrags mit Versand. Trägst du Drucke als Position ein, sind die eBay-Gebühren im Preisvorschlag schon drin, damit deine Marge bleibt: die feste Gebühr und die auf den Versand nur einmal je Auftrag. Kommt später ein Druck dazu, bleiben die Preise der anderen Positionen. Ohne Aufschlag bleibt es bei Aufträgen, die schon bei eBay gekauft sind oder nicht über eBay laufen. Der **VK-Vorschlag** in der Liste der Drucke ist ohne Gebühren.

### Lieferschein, Rechnung und Infobrief

Im Schritt **Kontrollieren und verpacken** öffnet **Lieferschein, Rechnung und Infobrief drucken** ein PDF mit allen Papieren für das Paket. Gibt es noch keine Rechnung, fehlt sie darin. Auf dem Lieferschein steht, was drin ist (ohne Preise), dazu die Nummer der eBay-Bestellung, dein Name mit Anschrift und E-Mail als Hersteller und zu jedem Artikel eine Modellnummer. Bei Sonderanfertigungen ist das die Auftragsnummer.

Die Angaben zum Hersteller und eine Nummer, an der man das Produkt erkennt, verlangt die EU-Verordnung zur Produktsicherheit. Sie gehören auf das Produkt oder, wo das nicht geht, auf die Verpackung oder einen beigelegten Zettel. Firma, Anschrift und E-Mail kommen aus Einstellungen → Firma & Rechnung.

Der **Infobrief** ist eine eigene Seite für den Kunden: Dank für den Kauf, woraus die Teile sind, worauf man achten muss, die Bitte um eine Bewertung und an wen man sich bei Fragen wendet.

- Beim ersten Drucken schreibt die KI den Text passend zum Auftrag. Du liest ihn durch, änderst ihn, wenn du willst, und nimmst **Speichern und drucken**. Danach druckt der Knopf sofort. Über **Infobrief ansehen** kommst du wieder an den Text.
- **✨ Neu schreiben** erstellt einen neuen Text, im Feld daneben kannst du Wünsche angeben. **Standardtext** setzt den Text von Layra ein. Den nimmt Layra auch, wenn keine KI eingerichtet ist oder sie nicht antwortet.
- Um die Bewertung bittet der Brief bei eBay oder bei Google. Hat der Kunde nicht bei eBay gekauft, steht dort nur Google. Unten stehen dafür QR-Codes: der für eBay führt den Kunden zu seinen Käufen, wo er die Bewertung abgibt, der für Google direkt zur Bewertung. Für Google brauchst du dazu den **Google-Bewertungslink** unter Einstellungen → Firma & Rechnung, sonst steht im Text nur, unter welchem Namen man dich dort findet. Nimmst du eBay oder Google aus dem Text, fehlt auch der Code.
- In den E-Mails steht keine Bitte um eine Bewertung, denn dort gilt sie als Werbung und braucht eine Einwilligung.
- Das Material kennt Layra von den Spulen der Drucke, aus der Druckdatei oder aus der Beschreibung der Position. Bekannt sind PLA, PETG, ABS, ASA, TPU, Nylon und PC. Ist es nicht bekannt, fehlt der Abschnitt dazu.
- An die KI gehen nur Artikel, Menge, Material, Marktplatz, deine Wünsche und dein Firmenname. Anrede, Kontakt und Unterschrift setzt Layra selbst ein. E-Mail und Telefon kommen aus Einstellungen → Firma & Rechnung.
- Mit **Ohne Infobrief drucken** bleibt er weg.
- Zwischenüberschriften beginnen mit `## `, Listenpunkte mit `- `. Hat ein Kunde auf Englisch angefragt, ist der Brief englisch.

### Auftrag anlegen

**+ Neuer Auftrag** öffnet einen leeren Auftrag. Alternativ entsteht einer, wenn du bei einem Druck, Artikel oder im Kalkulator „Neuer Auftrag“ wählst.

Jeder neue Auftrag bekommt eine eindeutige Nummer aus dem Datum und fünf zufälligen Ziffern, z. B. A-20261225-48213. Sie steht auf Angebot und Rechnung und in den Mails, und der Kunde fragt damit im Shop den Stand ab. Ältere Aufträge behalten ihre Nummer (z. B. A-12).

Links trägst du ein:

- **Titel** (nur intern, z. B. „20 Schlüsselanhänger“)
- **Kunde** (Name oder Firma). Beim Tippen schlägt Layra frühere Kunden vor. Wählst du einen, werden Anschrift und E-Mail übernommen, wenn die Felder noch leer sind.
- **Anschrift** (mehrzeilig, steht im Adressfenster der Rechnung)
- **E-Mail**, **Status**, **interne Notiz**

Vergiss nicht **Speichern**.

### Positionen

Rechts stehen die Positionen. Du kannst hinzufügen:

| Knopf | Was passiert |
| --- | --- |
| + Druck hinzufügen … | erfassten Druck wählen. Beschreibung „3D-Druck: Dateiname“, Preis = Preisvorschlag mit eBay-Gebühren, Kosten = echte Druckkosten |
| + Mehrere Drucke … | mehrere Drucke auf einmal zuordnen oder eintragen (siehe Drucke und Aufträge) |
| + Position | freie Position mit Beschreibung, Menge, Einzelpreis und Kosten |
| + Manueller Druck | einen Druck von Hand eintragen (siehe oben) und direkt als Position übernehmen. Leerer Preis = Preisvorschlag |
| + Artikel … | einen Artikel aus der Artikelliste übernehmen |
| + Rabatt | Rabatt in Prozent der Zwischensumme oder als fester Betrag, wird als Position mit negativem Betrag eingetragen |
| + Versand … | Versandart wählen: setzt die Versandposition mit Preis und Porto (eine vorhandene Versandposition wird ersetzt). „frei eingeben …“ öffnet eine freie Position mit „Versand“ vorausgefüllt |

**Beschreibung**: Die erste Zeile ist der Artikel und steht fett auf der Rechnung. Weitere Zeilen stehen klein darunter (Farbe, Material, Maße).

Mit **↑** und **↓** änderst du die Reihenfolge, **Bearbeiten** ändert Text, Menge, Preis und Kosten, **Entfernen** nimmt die Position heraus (der Druck selbst bleibt erhalten und ist wieder frei).

**Kalkulation** (nur für dich): zeigt, wie der Preis einer Position zustande kam, mit Druckzeit, Gramm je Filament, Filament, Strom, Verschleiß, Fehldruck-Puffer, Arbeitszeit, Extras, Marge, Mindestpreis, Aufschlag der Qualität, Farbaufschlag und eBay-Gebühr. Layra speichert das für Positionen aus Shop-Anfragen (geschätzt aus dem Modell) und aus dem Kalkulator. Hast du das Modell im Slicer vorbereitet, trägst du dort die echte Druckzeit und die Gramm pro Filament ein (mit **+ Filament** eine Zeile je Farbe), dazu Arbeitszeit oder Extras. Layra rechnet sofort neu und zeigt den Preis im Auftrag neben dem neu berechneten. **Nur Kosten übernehmen** ändert nur die Kosten (der Preis für den Kunden bleibt), **Preis und Kosten übernehmen** auch den Einzelpreis. Läuft der Auftrag als eBay-Angebot, geht nur „Nur Kosten“; ist das Angebot verschickt oder schon eine Rechnung geschrieben, weist Layra darauf hin. Bei älteren Positionen ohne gespeicherte Kalkulation rechnet Layra beim Öffnen nach: bei Shop-Anfragen aus der 3D-Datei und Material, Farben, Qualität und Stückzahl der Position, bei erfassten Drucken aus Druckzeit und Filament des Drucks, jeweils mit deinen heutigen Einstellungen. Das steht als **Nachgerechnet** im Dialog, weil die Zahlen vom damaligen Preis abweichen können. Nur bei freien Positionen ohne solche Daten bleiben die Felder leer; die Knöpfe zum Übernehmen gehen dann erst, wenn Druckzeit oder Filament eingetragen ist, damit nie 0 € übernommen werden. Die Kalkulation steht nie auf Angebot, Rechnung, in Mails, bei eBay oder im Shop.

Unten siehst du **Kosten**, **Gewinn** und **Summe** des Auftrags. Bei eBay-Bestellungen und laufenden eBay-Angeboten steht dazwischen **eBay-Gebühren**, die Layra vom Gewinn abzieht (mit „~“ geschätzt, sonst wie von eBay berechnet; siehe Einstellungen → eBay). Kosten und Gebühren stehen nie auf Angebot oder Rechnung.

### Rabattcodes

Unter **Aufträge → Rabattcodes** legst du Codes wie `DENNIS10` an:

- **Code**: Buchstaben, Ziffern, `-` und `_`. Groß- und Kleinschreibung spielt beim Einlösen keine Rolle, Layra speichert ihn in Großbuchstaben.
- **Art und Rabatt**: Prozent (z. B. 10 %) oder fester Betrag (z. B. 5,00 €).
- **Mindestbestellwert**, **Gültig ab / bis** und **Höchstens einlösbar** sind optional. Leer heißt: ohne Grenze.
- **aktiv**: Ein inaktiver Code kann nicht eingelöst werden, die Statistik bleibt erhalten. Das ist meist besser als Löschen.

Die Liste zeigt für jeden Code, wie oft er **eingelöst** wurde (Aufträge mit dem Code, die nicht storniert sind), wie viel **Rabatt** du damit gegeben hast und den **Umsatz** dieser Aufträge. Ein Klick auf die Zahl bei „Eingelöst“ zeigt die Aufträge mit diesem Code.

**Code einlösen**: Kunden geben den Code im Shop bei „Eigenes Modell drucken“ ein und sehen den Preis gleich mit Rabatt. Im Auftrag trägst du ihn unter den Knöpfen der Positionen ein (**Code anwenden**). Layra fügt dann die Position „Rabattcode DENNIS10 (10 %)“ mit negativem Betrag ein. Sie steht so auf Angebot und Rechnung.

- Ein Prozent-Rabatt rechnet sich neu, wenn du Positionen änderst, hinzufügst oder entfernst. Versandpositionen (das erste Wort ist „Versand“, „Versandkosten“ oder „Versandpauschale“) werden nicht rabattiert.
- Die Rabattposition lässt sich nicht bearbeiten. **Code entfernen** oder **Entfernen** an der Position nimmt den Code aus dem Auftrag.
- Den Code siehst du in der Auftragsliste neben dem Titel und in der Karte der Shop-Anfrage.
- Änderst du einen Code (z. B. den Prozentsatz), passen sich offene Aufträge an. Geschriebene Rechnungen bleiben, wie sie sind.
- Passt ein Code bei einer Shop-Anfrage nicht (abgelaufen, aufgebraucht …), kommt die Anfrage trotzdem an, und in der internen Notiz steht, warum der Code nicht angewendet wurde.

#### Rabattcodes bei eBay

Ist eBay verbunden, hat jeder Code den Haken **Auch bei eBay einlösbar**. Layra legt den Code dann bei eBay als privaten Gutschein (Coded Coupon) für alle deine eBay-Angebote an. Kunden geben ihn beim Kauf auf eBay ein. Privat heißt: eBay zeigt den Code nirgends an, du gibst ihn selbst weiter.

- eBay verlangt einen Code mit **8 bis 15 Zeichen** (Buchstaben, Ziffern, höchstens zwei `-`, kein `_`) und bei Prozent einen ganzen Wert von **5 bis 80 %**. Der Code muss bei ganz eBay einmalig sein. Ist er schon vergeben, meldet eBay einen Fehler.
- Mindestbestellwert und Gültigkeit gehen mit zu eBay. Ohne „Gültig bis“ läuft der Gutschein ein Jahr, Layra verlängert ihn bei Bedarf.
- **Höchstens einlösbar** kennt eBay nur pro Käufer. Layra zählt deshalb selbst: Ist der Code so oft eingelöst (im Shop, in Aufträgen und bei eBay zusammen), pausiert Layra den Gutschein bei eBay. Das gilt auch, wenn du den Code auf inaktiv setzt oder er abläuft.
- Läuft der Gutschein schon, lassen sich bei eBay nur noch das Ende ändern, nicht Code, Rabatt, Mindestbestellwert oder Beginn. Layra lässt diese Felder dann nicht mehr ändern. Lege dafür einen neuen Code an.
- Löschst du den Code oder nimmst den Haken heraus, entfernt Layra den Gutschein bei eBay.
- Wird der Gutschein bei einer eBay-Bestellung eingelöst, steht im Auftrag die Position „eBay-Rabatt: DENNIS10“ und der Code. Die Bestellung zählt in der Liste mit.
- Die Spalte **eBay** zeigt, ob der Gutschein läuft, geplant oder pausiert ist. Bei einem Fehler steht dort eBays Meldung. Layra gleicht alle 10 Minuten ab, sofort mit **eBay abgleichen**.
- Als Bild nimmt eBay dein Logo (Einstellungen → Firma & Rechnung) auf weißem Hintergrund.

Voraussetzungen bei eBay: Gutscheine gibt es nur mit einem **eBay-Shop-Abo**. Außerdem braucht Layra die Berechtigung für Marketing. Wenn du Layra vor Version 2.19 mit eBay verbunden hast, verbinde es unter Einstellungen → eBay einmal neu.

### Status

| Status | Bedeutung |
| --- | --- |
| Anfrage | neue Anfrage aus dem Shop, noch nicht geprüft |
| Angebot gesendet | Angebot per Mail verschickt, der Kauf bei eBay steht aus |
| offen | angelegt bzw. angenommen, noch nicht begonnen |
| in Arbeit | wird gedruckt |
| fertig | verpackt, noch nicht übergeben |
| abgerechnet | übergeben oder verschickt, die Rechnung ist geschrieben |
| storniert | abgesagt |

Den Status setzt Layra selbst, wenn du den Ablauf benutzt. Von Hand ändern kannst du ihn trotzdem jederzeit. Schickst du das Angebot, geht der Auftrag auf **Angebot gesendet**, wenn er auf Anfrage oder offen stand. Ist er schon gekauft, hat er eine Rechnung oder ist er weiter (in Arbeit, fertig), bleibt der Status. Kauft der Kunde das eBay-Angebot, geht der Auftrag wieder auf **offen**, mit dem ersten Druck auf **in Arbeit** und mit **Verpackt** auf **fertig**.

Einen stornierten Auftrag setzt **Wieder aufnehmen** im Ablauf zurück auf **offen**. Er macht dort weiter, wo er stand, auch wenn das Angebot abgelaufen war und der Kunde doch noch möchte. Bestellungen, die von eBay oder Etsy kamen, lassen sich nicht wieder aufnehmen. Dort kauft der Kunde neu.

### Angebot

**Angebot (PDF)** erzeugt ein Angebot im gleichen Layout wie die Rechnung, mit Angebotsdatum und „Gültig bis“ (Standard und Höchstwert 28 Tage, einstellbar unter Firma & Rechnung). Mit eBay liegt der letzte Tag ein bis zwei Tage früher, denn Layra beendet das eBay-Angebot, bevor eBay es verlängert und noch einmal berechnet. Das Angebot wird nicht gespeichert und bekommt keine eigene Nummer, es trägt die Auftragsnummer. Ändern sich die Positionen, erzeugst du es einfach neu.

Verschickt wird es im Ablauf im Schritt **Angebot senden**. Dort stehen Preis, Versandart und Gesamtbetrag. **Angebot senden** stellt den Auftrag bei eBay ein und schickt dem Kunden eine E-Mail mit dem Angebot als PDF und dem Link zum Kaufen. Layra schickt nie ein Angebot, ohne dass du geklickt hast. Mit **Text ansehen** liest und änderst du die E-Mail vorher (bei englischsprachigen Shop-Kunden ist sie auf Englisch). Ist eBay nicht verbunden, geht nur die E-Mail raus. Fehlt die E-Mail-Adresse, wird nur bei eBay eingestellt, und den Link gibst du selbst weiter.

Kauft der Kunde nicht, erinnert ihn Layra nach 7 Tagen einmal per E-Mail an das Angebot, mit Link und Gültigkeit. Läuft das Angebot ab, beendet Layra es bei eBay und setzt den Auftrag auf **storniert**, mit einem Vermerk in der internen Notiz. Beides stellst du unter Einstellungen → Automatik ein oder ab. Für Angebote, die vor dem Update auf 2.55 verschickt wurden, passiert nichts davon.

**Absagen** und **Angebot zurückziehen** beenden ein laufendes eBay-Angebot, stornieren den Auftrag und schicken dem Kunden auf Wunsch eine E-Mail.

### Kunde zahlt anders

Kauft der Kunde nicht bei eBay, klickst du im Schritt **Angebot senden** oder **Kunde kauft bei eBay** auf **Kunde zahlt anders** und wählst **Überweisung**, **PayPal** oder **Bar bei der Übergabe**. Layra

- beendet das eBay-Angebot, damit es niemand mehr kaufen kann. Hat der Kunde gerade doch gekauft, sagt Layra dir das und ändert nichts,
- schreibt die Rechnung und schickt sie dem Kunden. Darin steht, wie der Kunde bezahlt, zum Beispiel mit deiner IBAN oder PayPal-Adresse aus Einstellungen → Firma & Rechnung,
- wartet mit dem Druck auf das Geld. Ist es da, klickst du **Geld ist da**, dann wird auch die Rechnung als bezahlt eingetragen. Willst du nicht warten, nimmst du **Trotzdem weiter**. Bei Barzahlung wartet Layra nicht.

Ist das Geld schon da, setz den Haken gleich im Fenster. Holt der Kunde die Ware ab, nimmt Layra den Versand aus dem Auftrag. Gebühren für eBay rechnet Layra dann nicht mehr ein.

### Rückfrage und Absage

**Rückfrage stellen** und **Absagen** öffnen eine fertige E-Mail an den Kunden. Mit den Knöpfen darüber (zum Beispiel **Farbe**, **Zu groß**, **Schutzrechte**) fügst du passende Sätze ein, den Rest schreibst du frei dazu. Nach einer Rückfrage wartet der Auftrag auf die Antwort. Liest Layra dein Postfach, erscheint sie im Auftrag, sonst findest du sie nur in deinem Mail-Programm. Eine Absage setzt den Auftrag auf **storniert**. Mit **Ohne E-Mail absagen** erfährt der Kunde nichts.

### Antworten von Kunden

Ist das Postfach eingerichtet (Einstellungen → E-Mail), holt Layra alle 2 Minuten neue E-Mails. Antwortet ein Kunde, steht sein Text im Auftrag unter **Nachrichten vom Kunden** und der Auftrag unter **Zu tun**. Was er aus früheren E-Mails mitschickt, blendet Layra aus, **Ganze E-Mail mit dem Verlauf zeigen** holt es zurück.

- **Antworten** öffnet eine fertige E-Mail mit Anrede und Gruß. Danach gilt die Nachricht als erledigt.
- **Erledigt** nimmt sie ohne Antwort von der Liste.
- Anhänge lädst du mit einem Klick herunter. **Zu den Dateien des Auftrags** legt sie dort ab. Fotos dort kann Layra auch für das eBay-Angebot nehmen, darum passiert das nie von selbst.
- Kommt eine E-Mail an den Kunden nicht an, steht auch das im Auftrag.

Layra erkennt den Auftrag daran, auf welche E-Mail der Kunde antwortet, an der Auftragsnummer oder an seiner Adresse. Hat ein Kunde mehrere Aufträge, nimmt Layra ohne andere Hinweise den neuesten. Stimmt das nicht, hilft **Anderer Auftrag**. Hat der Kunde schon auf ein Angebot geantwortet, verschickt Layra keine Erinnerung mehr dazu.

### Postfach

Die Seite **Postfach** zeigt alle E-Mails, auch die ohne Auftrag. Du kannst sie dort lesen, beantworten, einem Auftrag zuordnen und löschen. Die Zahl in der Leiste zählt die ungelesenen. Was Layra selbst verschickt hat, erscheint nicht.

Layra liest das Postfach nur: Dort bleibt alles liegen und ungelesen, auch wenn du es in Layra liest oder löschst. Beim ersten Mal holt Layra die letzten 30 Tage. E-Mails ohne Auftrag löscht Layra bei sich nach 90 Tagen, die anderen zusammen mit dem Auftrag. Sehr große E-Mails (über 30 MB) zeigt Layra ohne Inhalt. Gelesen wird nur der Posteingang, nicht der Spam-Ordner.

### Dateien

Jeder Auftrag hat einen Bereich **Dateien**. Dort liegen die 3D-Dateien aus Shop-Anfragen (STL, 3MF, OBJ oder AMF), und du kannst mit **Datei hinzufügen** eigene Dateien ablegen (z. B. das Slicer-Projekt oder Fotos). Bei Druckdateien steht die gelesene Druckzeit mit den Gramm dabei. Mit **+ Aus Bibliothek …** kopierst du ein Modell aus der Modell-Bibliothek in den Auftrag, **In Bibliothek** übernimmt eine 3D-Datei des Auftrags in die Bibliothek. Ein Klick auf den Namen lädt die Datei herunter. Vor 3D-Dateien steht ein kleines Vorschaubild in den Farben der Datei; ein Klick darauf zeigt es groß. Dateien, die zu groß oder zu aufwendig sind, bekommen kein Vorschaubild. Die Dateien liegen in der Layra-Datenbank und sind damit in der Datensicherung enthalten.

### E-Mails

Kunden aus dem Shop und von eigenen Aufträgen hält Layra auf dem Laufenden, wenn im Auftrag eine E-Mail-Adresse steht:

| E-Mail | Wann |
| --- | --- |
| Rechnung | sobald sie geschrieben ist, als PDF |
| Zahlung erhalten | nach **Geld ist da**. Entfällt, wenn schon in der E-Mail mit der Rechnung steht, dass die Zahlung da ist |
| Druck läuft | 10 Minuten nach dem Start des ersten Drucks. Bricht er vorher ab, geht nichts raus |
| Druck fertig | wenn alles gedruckt ist |
| Bereit zur Abholung | nach **Liegt bereit**, wenn der Kunde die Ware abholt |
| Paket unterwegs | wenn das Paket abgegeben ist, mit der Sendungsnummer, soweit Layra sie kennt |

Jede davon bekommt der Kunde höchstens einmal, auf Deutsch oder Englisch, je nach Sprache der Anfrage. Nach deinem Klick wartet Layra noch eine Minute. So lange steht unter dem Ablauf, was an wen rausgeht, mit **Jetzt senden** und **Nicht senden**. Nimmst du den Schritt zurück, wird auch die E-Mail nicht verschickt. Was ein Drucker auslöst, geht nur zwischen 8 und 21 Uhr raus, nachts wartet es bis zum Morgen. Klappt der Versand nicht, versucht Layra es mehrmals und meldet sich dann unter **Zu tun**.

Abschalten kannst du jede einzeln unter Einstellungen → E-Mail. Wer einen Artikel bei eBay oder Etsy kauft, bekommt von Layra nur die Rechnung, den Rest melden eBay und Etsy selbst.

Unter **Von Layra verschickt** im Auftrag siehst du jede Mail, die Layra dazu verschickt hat, mit Empfänger und ob der Versand geklappt hat. Fährst du über „fehlgeschlagen“, steht dort der Grund.

### eBay-Angebot

Ist eBay eingerichtet (Einstellungen → eBay), hat jeder Auftrag eine Karte **eBay**. **Bei eBay einstellen** legt ein Sofort-Kaufen-Angebot mit Menge 1 an, Titel zum Beispiel „Reserviert für Erika M.: Kamera Halter v2“. Weil das Angebot öffentlich ist, steht dort nur der Vorname und der erste Buchstabe des Nachnamens.

- **Preis**: Summe der Positionen. Versand-Positionen (das erste Wort ist „Versand“, „Versandkosten“ oder „Versandpauschale“) bleiben draußen, den Versand berechnet eBay über die Versandrichtlinie. Hast du den Versand mit **+ Versand …** als Versandart eingetragen, nimmt das Angebot deren Richtlinie, sonst die Standard-Versandrichtlinie.
- **Bilder**: zuerst die Fotos (JPG, PNG, WebP) aus den **Dateien** des Auftrags, danach eine Vorschau jeder 3D-Datei (STL, 3MF, OBJ, AMF), zusammen höchstens 12. So hat auch eine Custom-Bestellung aus dem Druckservice ein Bild vom bestellten Teil, ohne dass du ein Foto machst. Ohne Foto und 3D-Datei nimmt Layra dein Logo.
- **Beschreibung**: die Positionen, der Hinweis, dass das Angebot für diesen Kunden reserviert ist, und bei Kleinunternehmern der Satz zu § 19 UStG.
- **Link kopieren** und **Beenden**. Ändert sich der Preis im Auftrag, erscheint **Neu einstellen**: Das alte Angebot wird beendet, ein neues eingestellt.
- Wird der Auftrag **storniert** (oder die Anfrage abgelehnt), beendet Layra das eBay-Angebot automatisch.
- Öffnest du den Auftrag, fragt Layra bei eBay nach, ob gekauft wurde. Dann holt Layra die Bestellung sofort, und eine Anfrage oder ein Angebot springt auf **offen**. Sonst schaut Layra alle 10 Minuten nach. Bezahlung und Versandetikett laufen über eBay.
- **Name und Adresse**: Nach dem Kauf stehen Name und Adresse des Käufers von eBay im Auftrag und damit auch auf der Rechnung. Lautet der Name in der Anfrage ganz anders, steht er in der internen Notiz. Hast du vorher selbst eine Adresse eingetragen, lässt Layra Name und Adresse, wie sie sind.
- **Kauf abgebrochen**: Der Auftrag ist dann storniert, bekommt den alten Namen zurück und die Adresse verschwindet wieder. Soll der Kunde neu kaufen, zum Beispiel weil die Adresse falsch war, klickst du im Ablauf auf **Wieder aufnehmen** und schickst das Angebot noch einmal. Layra stellt es bei eBay neu ein. Ein Versandlabel aus dem ersten Kauf gilt nicht mehr, der Schritt **Versandlabel** ist beim zweiten Kauf wieder offen. Brichst du den Kauf selbst ab, nimm bei der Frage „Artikel wiedereinstellen?“ **Nein**. Sonst stellt eBay das alte Angebot von selbst wieder ein, und es steht neben dem neuen.

Hinter **Text ansehen** im Schritt „Angebot senden“ gibt es den Haken **Bei eBay einstellen und den Link einsetzen**. Er fügt die Zeile „Kaufen und bezahlen kannst du es direkt bei eBay …“ in den Text ein. Beim Senden stellt Layra das Angebot ein und setzt den Link an der Stelle `{eBay-Link}` ein. Ohne den Haken (oder solange eBay nicht verbunden ist) steht im Text, dass der eBay-Link in einer eigenen E-Mail folgt. Schick ihn dann nach, sobald das Angebot eingestellt ist.

Wichtig: eBay kennt keine privaten Angebote nur für einen Käufer. Das Angebot ist öffentlich auffindbar, der Titel macht klar, für wen es gedacht ist. Passt der Name des Käufers nicht zu dem aus der Anfrage, sagt Layra dir das im Ablauf und in der E-Mail über die Bestellung. Oft ist es nur das eBay-Konto eines Angehörigen. Kennst du den Käufer nicht, brich den Kauf bei eBay ab. Die Rechnung geht in diesem Fall an die E-Mail-Adresse, die eBay für den Käufer nennt, und nicht an den Kunden aus der Anfrage.

### Etsy-Bestellungen

Ist Etsy verbunden, holt Layra alle 10 Minuten die bezahlten Etsy-Bestellungen (sofort: Einstellungen → Etsy → **Bestellungen jetzt abrufen**). Jede wird ein Auftrag mit dem Etikett **Etsy** (Filter **Etsy** in der Auftragsliste), Status **offen**, Anschrift und E-Mail des Käufers und den Positionen: Artikel aus Layra mit Name, Variante, Details und Kosten, ein Etsy-Rabatt (Gutschein oder Aktion) als eigene Position, dazu der Versand, benannt nach der Versandart des Artikels. Hat der Käufer Etsy eine Nachricht mitgegeben, steht sie in der Karte **Nachricht des Käufers**.

- **Bestand**: Die verkauften Stück gehen vom Bestand ab (bei Varianten von der gekauften Variante), im Inventar-Verlauf als „Etsy-Verkauf“. Etsy hat seine eigene Menge schon gesenkt, das eBay-Angebot des Artikels bekommt den neuen Bestand sofort.
- **Versand**: Im Ablauf im Schritt **Paket abgeben** Versanddienst wählen, Sendungsnummer eintragen, **Versand melden**. Ohne Sendungsnummer meldet Layra die Bestellung nur als versendet. Der Auftrag geht auf **abgerechnet** (ohne Rechnung auf **fertig**). Hast du den Versand direkt bei Etsy gemeldet, übernimmt Layra das beim nächsten Abgleich.
- **Rechnung**: Layra schreibt zu jeder Etsy-Bestellung eine Rechnung mit der Zahlungsart („Zahlungsart: Kreditkarte (über Etsy)“), gleich als **bezahlt**, denn Etsy gibt Bestellungen erst nach der Zahlung weiter. Abschalten kannst du das unter Einstellungen → Etsy. Sobald die Bestellung bezahlt ist, schickt Layra die Rechnung automatisch per Mail an den Käufer (siehe Rechnung per Mail).
- **Storno**: Wird die Bestellung bei Etsy storniert oder voll erstattet, setzt Layra Auftrag und Rechnung auf **storniert**. Ob die Teile wieder im Lager liegen, fragt der Ablauf danach: **Zurück in den Bestand** bucht sie ein.
- **Etsy-Gebühren**: Etsy meldet keine Gebühren pro Bestellung. Layra schätzt sie mit den Werten aus Einstellungen → Etsy (Transaktionsgebühr, Zahlungsabwicklung, Einstellgebühr je Stück, Umsatzsteuer auf die Etsy-Gebühren) und zieht sie vom Gewinn ab (immer mit „~“, in der Auftragsliste „davon Etsy“). Sie stehen nie auf der Rechnung. Die genauen Beträge findest du in deiner monatlichen Etsy-Rechnung.

### eBay-Bestellungen

Layra holt alle 10 Minuten neue eBay-Bestellungen (sofort: Einstellungen → eBay → **Bestellungen jetzt abrufen**). Jede bezahlte Bestellung wird ein Auftrag mit dem Etikett **eBay**, Status **offen**, Anschrift des Käufers und den Positionen (Artikel aus Layra mit Name, Details und Kosten, dazu der Versand, benannt nach der Versandart des Artikels und mit deren Porto als Kosten). In der Auftragsliste findest du sie unter dem Filter **eBay**.

- Kauft ein Kunde sein **Custom-Angebot** („Reserviert für …“), legt Layra keinen neuen Auftrag an, sondern setzt den bestehenden auf **offen** und übernimmt die Lieferanschrift.
- Hat der Käufer bei der Bestellung eine Nachricht geschrieben, steht sie in der Karte **Nachricht des Käufers**. Die Karte **eBay-Bestellung** zeigt, bis wann eBay den Versand erwartet, und eine Erstattung, falls es eine gab.
- Kaufst du das Label nicht bei eBay, meldest du den Versand im Ablauf im Schritt **Paket abgeben**: Versanddienst wählen, Sendungsnummer eintragen, **Versand melden**. Der Käufer sieht die Sendungsverfolgung bei eBay.
- **Bei eBay öffnen** führt direkt zur Bestellung bei eBay. Dort kaufst du das Versandlabel. Layra holt die Sendungsnummer danach beim nächsten Abgleich und zeigt sie mit dem Link **Sendung verfolgen**, eintragen musst du sie nicht.
- Bittet der Käufer um einen Abbruch, steht unter **Zu tun** „Stornowunsch beantworten“. Das entscheidest du bei eBay. Nimm dabei auf die Frage „Artikel wiedereinstellen?“ **Nein**, Layra bietet den Artikel wieder an, sobald er im Bestand ist. Wird die Bestellung dort storniert, setzt Layra den Auftrag auf **storniert** (außer er ist schon abgerechnet) und fragt, ob die Ware zurück in den Bestand geht. Dasselbe passiert nach einer Erstattung, zum Beispiel bei einer Rücksendung.
- **Rechnung**: Layra schreibt zu jeder eBay-Bestellung automatisch eine Rechnung mit der Zahlungsart aus eBay (z. B. „Zahlungsart: PayPal (über eBay)“). Ist die Zahlung schon da (PayPal, Kreditkarte …), steht die Rechnung gleich auf **bezahlt**, mit dem Zahlungsdatum von eBay. Bei Überweisung bleibt sie **offen** („Die Zahlung ist noch offen“), bis eBay den Zahlungseingang meldet, dann setzt Layra sie auf bezahlt. Wird die Bestellung storniert, wird auch die Rechnung storniert. Die Karte zeigt einen Link zur Rechnung. Abschalten kannst du das unter Einstellungen → eBay. Sobald die Bestellung bezahlt ist, schickt Layra die Rechnung automatisch per Mail an den Käufer (siehe Rechnung per Mail).
- **eBay-Gutscheine**: Hat der Käufer einen Gutschein oder Rabatt von eBay genutzt, übernimmt Layra ihn als Position „eBay-Rabatt: Name“, damit Auftrag und Rechnung zum bezahlten Betrag passen. War es ein Gutschein, den Layra aus einem Rabattcode angelegt hat, steht der Code am Auftrag und die Bestellung zählt beim Code mit (siehe Rabattcodes bei eBay).
- **eBay-Gebühren**: Layra zieht Verkaufsprovision und Fixgebühr der Bestellung vom Gewinn ab, in der Auftragsliste unter Kosten („davon eBay“). Bis eBay die Gebühren der Bestellung meldet, sind sie mit den Werten aus Einstellungen → eBay geschätzt (mit „~“), danach nimmt Layra die echten. Bei stornierten Bestellungen rechnet Layra keine Gebühren (eBay schreibt sie gut). Die Gebühren erscheinen nie auf der Rechnung.
- **Käuferdaten gelöscht**: Hat der Käufer sein eBay-Konto gelöscht, entfernt Layra Name und Adresse aus dem Auftrag. Die Rechnung bleibt (siehe Einstellungen → eBay, Löschmeldungen von eBay).
- Der Auftrag bleibt bis zum Versand in **offen**, damit du siehst, was noch zu drucken und zu verschicken ist. Meldest du den Versand, geht er auf **abgerechnet** (ohne Rechnung auf **fertig**).

### Versandlabel drucken

eBay gibt gekaufte Labels nicht an andere Programme weiter. Lade das Label deshalb bei eBay als PDF herunter und zieh es im Auftrag in den Schritt **Versandlabel**. PNG geht auch. Es bleibt beim Auftrag gespeichert, **Drucken** öffnet es jederzeit wieder.

- **Ausschnitt**: Bei eBay liegt das Label auf einer Hälfte einer A4-Seite. Layra sucht die Strichcodes und nimmt nur diesen Teil, das blaue Feld. Stimmt es nicht, zieh mit der Maus ein neues Feld auf. **Automatisch** stellt den Vorschlag wieder her.
- **Stelle auf dem Bogen**: Layra nimmt das nächste freie Etikett. Sobald du auf **PDF zum Drucken** klickst, gilt es als bedruckt, der Testdruck zählt nicht. Mit einem Klick wählst du ein anderes, **Neuer Bogen** macht alle wieder frei. Ist ein Bogen voll, fängt Layra von selbst einen neuen an.
- **Etikettenbogen**: Der Bogen mit 4 Etiketten (102 × 145,5 mm) ist schon angelegt. Andere Bögen legst du unter Artikel → Etiketten an.
- **Größe**: Layra dreht das Label, wenn es nötig ist, und verkleinert es so, dass rundum 4 mm frei bleiben. Größer als im Original wird es nie, verzerrt wird es auch nicht.

Mach vor dem ersten Label einen **Testdruck** auf normales Papier und halte ihn gegen den Bogen. Wähle beim Drucken **Tatsächliche Größe** bzw. 100 %.

### Kopieren und Löschen

**Kopieren** legt einen neuen offenen Auftrag mit denselben Kundendaten und Positionen an (ohne Verknüpfung zu den Drucken). Praktisch für Stammkunden und Nachbestellungen.

**Löschen** entfernt den Auftrag mit Positionen, Dateien und Mails. Läuft dazu noch ein eBay-Angebot, beendet Layra es vorher. Drucke und bereits erstellte Rechnungen bleiben erhalten.

Shop-Anfragen, aus denen kein Kauf wurde, löscht Layra nach 180 Tagen von selbst, so wie es die Datenschutzerklärung im Shop verspricht. Nicht gelöscht wird, was gekauft oder berechnet wurde oder noch als Angebot läuft. Die Frist änderst du unter Einstellungen → Automatik.

## Rechnungen

### Rechnung schreiben

Bei Käufen auf eBay und Etsy und bei **Kunde zahlt anders** schreibt Layra die Rechnung selbst. Sonst klickst du im Auftrag auf **Rechnung schreiben**, wählst, wie der Kunde zahlt, prüfst Rechnungsdatum und Liefer-/Leistungsdatum und trägst auf Wunsch einen Hinweis ein (z. B. „Abholung am 12.12.“). Ist das Geld schon da, setz den Haken. Layra

- vergibt eine eindeutige Nummer aus dem Rechnungsdatum und fünf zufälligen Ziffern (z. B. RE-20261225-48213). Ältere Rechnungen behalten ihre Nummer,
- übernimmt Kunde und Positionen **eingefroren**: spätere Änderungen am Auftrag ändern die Rechnung nicht,
- setzt das Fälligkeitsdatum (Rechnungsdatum + Zahlungsziel),
- setzt den Auftrag auf „abgerechnet“, wenn die Ware schon übergeben ist,
- und schickt die Rechnung dem Kunden. Nimmst du den Haken dafür weg, öffnet sich das PDF zum Drucken oder Speichern.

Für eine Rechnung braucht der Auftrag einen Kundennamen und mindestens eine Position.

### Das PDF

Die Rechnung ist ein A4-Brief nach DIN 5008 für Fensterumschläge (Falz- und Lochmarken am Rand) und für Schwarz-Weiß-Drucker gestaltet:

- oben Logo, Firmenname, Zeile darunter sowie „Rechnung“ und die Nummer
- Absenderzeile und Kundenanschrift im Adressfenster, rechts Datum, Leistungsdatum, Auftragsnummer und Fälligkeit
- Überschrift, Einleitung, Positionstabelle, Gesamtbetrag
- Hinweis zur Kleinunternehmerregelung (§ 19 UStG), wenn eingestellt
- Zahlungshinweis: je nach Zahlungsart die Bitte um Überweisung mit Rechnungsnummer, um Zahlung per PayPal oder bar bei der Übergabe, bei bezahlten Rechnungen das Zahlungsdatum
- Fußzeile mit Anschrift, Kontakt, Steuernummer und Bankverbindung

Lange Rechnungen laufen automatisch auf weitere Seiten, mit Seitenzahlen.

### Zahlungseingang, Storno, Überfällig

In **Rechnungen**:

- **Bezahlt**: Datum des Zahlungseingangs eintragen. Dasselbe macht **Geld ist da** im Ablauf des Auftrags. Das PDF zeigt danach „Der Betrag wurde am … beglichen“ statt der Zahlungsaufforderung. **Offen** nimmt das zurück.
- **Stornieren**: Die Rechnung bleibt mit ihrer Nummer erhalten (Rechnungen werden nie gelöscht, damit keine Nummer doppelt vergeben wird) und wird als storniert gekennzeichnet. Für den Auftrag kannst du danach eine neue Rechnung schreiben.
- **Überfällig**: offene Rechnungen nach dem Fälligkeitsdatum sind rot markiert und oben gezählt.

### Rechnung per Mail

Rechnungen gehen in der Regel von selbst raus. Mit **Per Mail** (in der Rechnungsliste und im Auftrag) schickst du eine noch einmal oder von Hand. Der Text enthält Betrag und Zahlungsweg bzw. den Dank für die Zahlung und lässt sich vorher ändern.

Bei **eBay- und Etsy-Bestellungen** geht die Rechnung raus, spätestens etwa eine Minute nachdem Layra die Zahlung gesehen hat (Layra fragt eBay und Etsy alle 10 Minuten ab). Voraussetzung ist ein eingerichtetes Mail-Konto. Jede Rechnung wird nur einmal automatisch verschickt, und nicht mehr, wenn du sie vorher selbst per Mail geschickt hast oder sie storniert ist. Klappt der Versand nicht, versucht Layra es noch viermal. Das Ergebnis steht im Auftrag unter **E-Mails**, auch wenn die Bestellung keine Mailadresse enthält. Abschalten kannst du den Versand unter Einstellungen → eBay und Einstellungen → Etsy.

Bei **allen anderen Aufträgen** geht sie raus, sobald du sie schreibst, wenn der Haken gesetzt ist.

### Jahresfilter und CSV-Export

Oben rechts wählst du ein Jahr. Die Kacheln zeigen dann offene, überfällige und bezahlte Beträge dieses Jahres. **CSV-Export** lädt die Rechnungen (des gewählten Jahres) als CSV-Datei für Excel oder deine Steuer (EÜR): Nummer, Datum, Leistungsdatum, Kunde, Auftrag, Betrag, Status, Fälligkeit und Zahlungsdatum.

## Shop-Anfragen

Kunden können im Shop unter „Eigenes Modell drucken“ bis zu 10 3D-Dateien in einer Anfrage hochladen (STL, 3MF, OBJ oder AMF; STEP und andere CAD-Formate nimmt der Shop nicht an). Für jede Datei wählen sie Material, Farbe, Qualität und Stückzahl. Layra übernimmt dabei:

1. **Auswahl**: Der Shop zeigt die Materialien und Farben, die du unter **Lager → Farben im Shop** festgelegt hast, und die Qualitäten aus Layra. Bei Farben, die nicht auf Lager sind, steht ein Hinweis, dass der Druck länger dauern kann. Hast du nichts festgelegt, zeigt er alles, was im Lager ist.
   Ist eine 3MF-Datei mehrfarbig, erkennt der Shop das und der Kunde wählt für jede Farbe der Datei eine dieser Farben, insgesamt höchstens 4 verschiedene (so viele Druckköpfe hat der Snapmaker U1). Im Auftrag und in den Mails steht dann z. B. „Weiß (1), Schwarz (2)“; die Zahl ist die Filamentnummer in der Originaldatei.
   Bei Projekten aus Bambu Studio und Orca Slicer legt Layra neben dem Original eine zweite Datei mit der Endung **_Farben.3mf** an. Darin liegen die Teile schon auf Filament 1 bis 4, gleiche Farben auf demselben Filament. Welche Farbe auf welches Filament gehört, steht in der internen Notiz des Auftrags. Bei bemalten Flächen, Filamentwechseln ab einer Höhe und Dateien aus PrusaSlicer gibt es nur das Original, der Grund steht dann ebenfalls in der Notiz.
2. **Unverbindlicher Preis**: Aus Volumen, Oberfläche und Größe des Modells schätzt Layra Gewicht und Druckzeit und rechnet mit deinem Kalkulator (Spulenpreis, Strom, Verschleiß, Fehldruckquote, Arbeitszeit, Marge) einen Richtpreis, dazu kommt der Aufschlag der gewählten Qualität. Der Kunde sieht eine Preisspanne (z. B. 7,50 – 10,50 €) und den Hinweis, dass sie unverbindlich ist. Darunter steht, was der Versand kostet: der Preis der günstigsten Versandart, in die das Paket passt (siehe Artikel → Versandarten). Passt keine, steht dort kein Betrag. Passt das Modell nicht in den Bauraum, sagt der Shop das gleich. Bei mehreren Farben zählt der durchschnittliche Preis der gewählten Spulen; für Abfall und Zeit beim Farbwechsel kommt je weitere Farbe ein kleiner Aufschlag dazu.
   Bei mehreren Dateien gibt es einen Preis und einmal Versand für alles zusammen. Layra legt die Teile dafür in Gedanken neben- und übereinander in ein Paket und zählt das Gewicht zusammen. Die Arbeitszeit je Anfrage, der Mindestpreis und die feste eBay-Gebühr zählen nur einmal, jede weitere Datei kostet so viel Arbeitszeit wie ein zweites Stück.
3. **Rabattcode**: Der Kunde kann einen Rabattcode eingeben (siehe Aufträge → Rabattcodes). Der Shop prüft ihn bei Layra und zeigt den Preis mit Rabatt.
4. **Anfrage**: Schickt der Kunde die Anfrage ab, legt Layra einen Auftrag mit Status **Anfrage** an, mit Kunde, Nachricht, einer Position zum Richtpreis je Datei, dem Rabattcode als eigene Position und den 3D-Dateien.
5. **Mails**: Ist ein E-Mail-Konto eingerichtet, bekommt der Kunde sofort eine Eingangsbestätigung mit Auftragsnummer und unverbindlichem Preis (mit Rabatt, falls ein Code genutzt wurde) und seiner Nachricht aus dem Formular (auf Deutsch oder Englisch, je nach Shop-Sprache), und du eine Benachrichtigung mit der 3D-Datei im Anhang. „Antworten“ auf die Benachrichtigung geht direkt an den Kunden. Mit Namen spricht die Bestätigung den Kunden nur an, wenn das Feld wie ein Name aussieht. In der Nachricht macht Layra Links und E-Mail-Adressen unanklickbar und kürzt sie auf 1000 Zeichen. So kann niemand über das Formular Links an fremde Adressen verschicken lassen. Steht unter Einstellungen → Shop-Anbindung die Adresse des Shops, enthält die Bestätigung auch den Link zur Statusseite.

Neue Anfragen stehen unter **Zu tun** und in der Liste unter dem Filter **Anfragen**.

### Was der Kunde sieht

Auf der Statusseite im Shop gibt der Kunde seine Anfragenummer und E-Mail-Adresse ein. Er sieht dann die Schritte Anfrage, Angebot, Kauf, Druck und Versand mit dem Datum, an dem sie erledigt waren.

- Solange das Angebot bei eBay offen ist, stehen dort der Preis, die Gültigkeit und ein Knopf zum Kaufen.
- Wartest du auf die Antwort zu einer Rückfrage, steht auch das da.
- Zahlt er nicht bei eBay, steht dort **Bezahlung**, bis das Geld da ist.
- Sobald Layra die Sendungsnummer kennt, kann der Kunde das Paket verfolgen. Holt er die Ware ab, steht dort statt des Versands, wann sie bereitliegt.
- Ist die Anfrage abgesagt oder das Angebot abgelaufen, sieht er das statt der Schritte.

Grundlage ist der Ablauf im Auftrag: Was du dort abhakst, sieht der Kunde beim nächsten Aufruf. Notizen, Dateien und Kosten sieht er nicht.

### Eine Anfrage bearbeiten

Der Ablauf im Auftrag führt dich durch:

1. **Anfrage prüfen**: Vorschau, Größe, Farbe und Nachricht ansehen. Passt alles, **Passt, weiter**. Ist etwas unklar, **Rückfrage stellen**, geht es nicht, **Absagen**.
2. **Druckdatei einlesen**: das Modell herunterladen, slicen und die Druckdatei auf das Feld ziehen. Layra übernimmt Druckzeit und Gramm und rechnet den Preis neu. Besteht die Anfrage aus mehreren Teilen, zieh alle Druckdateien auf einmal hinein: Heißen sie wie die Teile, ordnet Layra jede der richtigen Position zu, sonst fragt Layra. Der Schritt ist fertig, wenn jedes Teil eine Druckdatei hat. Liegen mehrere Teile auf einer Platte, übernimm die Datei für eines davon, setz bei den anderen in der Kalkulation Druckzeit und Filament auf 0 und passe die Preise von Hand an.
3. **Angebot senden**: Preis und Versand prüfen, dann **Angebot senden**. Layra stellt es bei eBay ein und schickt dem Kunden PDF und Link.
4. Der Kunde kauft bei eBay. Layra merkt das spätestens nach 10 Minuten, und unter **Zu tun** steht „Drucken“.
5. Drucken, kontrollieren, verpacken, Label kaufen und abgeben. Die Rechnung schreibt und verschickt Layra.

Der Kunde kann den Stand seiner Anfrage im Shop mit Auftragsnummer und E-Mail-Adresse abfragen (z. B. „Anfrage eingegangen, wird geprüft“, „Angebot verschickt“, „Wird gedruckt“).

### Anfrage zu einem Artikel

Fragt jemand nach einem Artikel, den es nur auf Anfrage gibt, bekommst du eine E-Mail, und unter **Aufträge** steht oben eine Karte **Artikelanfragen**. Ein Auftrag wird dafür nicht angelegt. In der Karte stehen Artikel, Variante, Stückzahl, Preis mit Versand und die Nachricht des Kunden:

- **Anfrage bestätigen**: Layra stellt den Artikel für höchstens 28 Tage bei eBay ein und schickt dem Kunden den Link zum Kaufen. Ist der Artikel schon bei eBay, nimmt Layra das laufende Angebot, solange es noch mindestens drei Tage läuft.
- **Rückfrage stellen** und **Absagen**: Du schreibst dem Kunden, bei eBay passiert nichts. Seine Antwort findest du unter **Postfach**, wenn Layra dein Postfach liest.

Kauft der Kunde, kommt der Auftrag wie jede andere Bestellung von eBay.

**Wunschfarbe**: Bei eBay gibt es die Farbe nicht zur Auswahl. Der Kunde bekommt deshalb in der E-Mail gesagt, welche Variante er dort kaufen soll: die mit denselben übrigen Merkmalen und dem höchsten Preis. Außerdem soll er die Farbe beim Kauf noch einmal nennen. Kommt innerhalb von 28 Tagen ein Kauf dieser Variante, zeigt dir Layra im Auftrag die Wunschfarbe und wer danach gefragt hat. Prüf dort, ob es derselbe Käufer ist.

Beantwortete Anfragen stehen noch 28 Tage in der Karte. Gelöscht werden sie zusammen mit den alten Shop-Anfragen, siehe **Shop-Anfragen ohne Kauf löschen** in den Einstellungen.

## Einstellungen

### Kosten

| Feld | Bedeutung |
| --- | --- |
| Strompreis (€/kWh) | dein Arbeitspreis |
| Ø Leistung Drucker (W) | gilt für Drucker ohne eigene Leistung und ohne Messgerät |
| Anschaffungspreis / Lebensdauer | ergibt die Abschreibung pro Druckstunde |
| Wartung / Verschleißteile (€/h) | Düsen, Riemen, PEI-Platten … pro Druckstunde |
| Gewinnmarge (%) | Aufschlag für den Preisvorschlag |
| Stundensatz Arbeit (€/h) | für die Arbeitszeit im Kalkulator |
| Fehldruckquote (%) | Puffer im Kalkulator |
| Warnung „fast leer“ (g) | Grenze für die Markierung im Lager |

### Drucker

Drucker erscheinen automatisch, sobald sie Daten senden. Du kannst ihnen einen **Anzeigenamen**, eine eigene **Leistung** und die **Nennleistung einer Bauraumheizung** geben. Ein Drucker, den es nicht mehr gibt, lässt sich entfernen (die Drucke bleiben).

**Aktives Cover**: Hat der Drucker ein aktives Cover eingebaut (z. B. das Gehäuse beim Snapmaker), setze den Haken, solange es eingebaut ist. snapmaker2mqtt meldet das Cover nicht, deshalb stellst du es hier ein. Jeder neue Druck merkt sich, ob er mit Cover lief. In der Liste **Drucke** steht dann „Cover“, und über **Bearbeiten** kannst du es für einen einzelnen Druck nachträglich ändern. Unter **Cover (W)** trägst du ein, wie viel Leistung das Cover zusätzlich braucht. Diesen Wert rechnet Layra nur bei Drucken ohne Messgerät dazu, ein Messgerät misst das Cover ohnehin mit. Auf der Seite Drucker zeigt die Druckerkarte ein „Cover“-Abzeichen.

Mit den Pfeilen **↑** und **↓** in der Spalte **Reihenfolge** legst du fest, in welcher Reihenfolge die Drucker auf der Seite Drucker erscheinen. Die Änderung gilt sofort. Neue Drucker kommen ans Ende.

### Strommessgeräte

Statt die Leistung zu schätzen, kann Layra den echten Verbrauch einer smarten Steckdose nehmen (Tasmota, Shelly, Zigbee2MQTT). Wähle pro Drucker eine **Vorlage**, ersetze im Topic den Gerätenamen und speichere. Gezählt wird nur, solange ein Druck läuft. Das Messgerät eines Filamenttrockners trägst du beim Trockner ein (Lager → Trockner).

Unter jedem Drucker steht eine zweite Zeile **↳ Bauraumheizung**. Hat die Heizung (z. B. Panda Breath) ein eigenes Messgerät, trägst du es dort ein. Dann zählt Layra den gemessenen Verbrauch der Heizung statt der Nennleistung, und die Karte auf der Seite Drucker zeigt die Watt der Heizung. Es gibt drei Fälle:

| Aufbau | Was du einträgst |
|---|---|
| Drucker und Heizung an einer gemeinsamen Steckdose | Messgerät beim Drucker, Haken **inkl. Heizung** |
| Drucker und Heizung je mit eigenem Messgerät | beide Zeilen ausfüllen, Haken **inkl. Heizung** weg |
| Nur die Heizung hat ein Messgerät | nur die Zeile **Bauraumheizung**, der Drucker läuft weiter mit der geschätzten Leistung |

Dasselbe Messgerät darf nicht in beiden Zeilen stehen, sonst würde die Heizung doppelt zählen. Layra lehnt das beim Speichern ab.

**Vorlagen**

| Vorlage | Topic | Feld Leistung | Feld Zähler | Einheit |
|---|---|---|---|---|
| Tasmota | `tele/GERÄT/SENSOR` | `ENERGY.Power` | `ENERGY.Total` | kWh |
| Shelly Gen2+ (Plus Plug, Plus 1PM …) | `GERÄT/status/switch:0` | `apower` | `aenergy.total` | Wh |
| Shelly PM Mini Gen3 | `GERÄT/status/pm1:0` | `apower` | `aenergy.total` | Wh |
| Shelly Gen1 | `shellies/GERÄT/relay/0/power` | (ganze Nachricht) | – | kWh |
| Zigbee2MQTT | `zigbee2mqtt/GERÄT` | `power` | `energy` | kWh |

Bei Shellys ab Gen2 (auch dem PM Mini Gen3) ist `GERÄT` das MQTT-Präfix aus den MQTT-Einstellungen des Shelly, standardmäßig seine Geräte-ID (z. B. `shellypmminig3-a0b1c2d3e4f5`). Damit der Shelly seine Werte überhaupt schickt, musst du dort **Generic status update over MQTT** einschalten. Er sendet dann bei jeder spürbaren Änderung die Leistung in W (`apower`) und den Zählerstand in Wh (`aenergy.total`).

### Materialien

Dichten für die Umrechnung von Millimetern in Gramm (PLA 1,24 g/cm³ …). Neue Materialien kannst du hinzufügen.

**Bauraumheizung nötig**: Mit diesem Haken rechnen Kalkulator und Shop die Heizung ein, auch wenn Layra ihren Verbrauch für das Material noch nicht gelernt hat (siehe Kalkulator → Gelernter Stromverbrauch). Bei ABS und ASA und ihren Varianten (z. B. ABS+, ASA-CF) ist er schon gesetzt.

### Firma & Rechnung

- **Logo**: PNG, JPG oder SVG. Am besten nur das Symbol, der Firmenname steht daneben. Mit dem Haken wird es beim Hochladen in Schwarz-Weiß umgewandelt.
- **Firmenname** (das erste Wort wird fett gedruckt), **Zeile unter dem Namen**, Inhaber, Anschrift, Kontakt.
- **Steuernummer**, **Bank**, **IBAN**, **BIC**: stehen in der Fußzeile. Ohne IBAN fehlt die Überweisungsbitte.
- **PayPal**: E-Mail-Adresse oder paypal.me-Link. Steht auf Rechnungen, die per PayPal bezahlt werden.
- **Google-Bewertungslink**: der Link aus deinem Google-Unternehmensprofil (**Rezensionen erhalten** oder **Um Rezensionen bitten**). Er steht als QR-Code unten auf dem Infobrief im Paket.
- **Rechnungsnummer-Präfix**: `{YYYY}` wird zum Jahr, `{YY}` zur zweistelligen Jahreszahl, `{MM}` zum Monat und `{DD}` zum Tag der Rechnung. Dahinter setzt Layra fünf zufällige Ziffern: `RE-{YYYY}{MM}{DD}-` ergibt RE-20261225-48213.
- **Zahlungsziel** in Tagen.
- **Überschrift**, **Einleitung** (`{name}` wird zum Firmennamen) und **Schlusstext** der Rechnung.
- **Angebot**: eigene Überschrift, Einleitung und Gültigkeit in Tagen.
- **Kleinunternehmer gem. § 19 UStG**: druckt den Hinweis, dass keine Umsatzsteuer berechnet wird.

### Backups

Layra macht von selbst Backups, ab Werk einmal am Tag. Ein Backup ist eine ZIP-Datei mit

- der kompletten Datenbank (Aufträge, Rechnungen, Kunden, Artikel mit Bildern, Modell-Bibliothek, Lager, Drucke, Shop-Dateien, Einstellungen, Benutzer),
- allen **Rechnungen als PDF**, nach Jahren sortiert (`rechnungen/2026/…`), und einer Rechnungsliste als CSV. Die PDFs lassen sich auch ohne Layra öffnen, z. B. für das Finanzamt.

Einstellungen:

- **Automatisches Backup**: alle 6 oder 12 Stunden, täglich, alle 2 Tage oder wöchentlich. Mit dem Haken **automatische Backups an** schaltest du es ab (nicht empfohlen, der Punkt oben wird dann gelb).
- **Immer behalten**: so viele der neuesten Backups bleiben liegen (ab Werk 14).
- **Dazu je Monat eins**: zusätzlich bleibt vom jeweiligen Monat das letzte Backup liegen, ab Werk für 12 Monate. Ältere löscht Layra.
- **Ordner auf dem Server**: leer lassen, dann landen die Backups in `/var/lib/layra/backups`. Für einen anderen Ordner (z. B. eine eingehängte NAS-Freigabe) muss der Dienst dort schreiben dürfen: `sudo systemctl edit layra`, dort `[Service]` und `ReadWritePaths=/mnt/nas/layra` eintragen, dann `sudo systemctl restart layra`.
- **Kopie außer Haus (WebDAV)**: Ein Backup nur auf demselben Server hilft nicht, wenn der Server kaputtgeht. Trag einen WebDAV-Ordner ein (Nextcloud, Hetzner Storage Box, Synology/QNAP-NAS, Strato HiDrive …), dann schickt Layra jedes Backup zusätzlich dorthin und räumt dort genauso auf. **Verbindung testen** schreibt eine kleine Testdatei. Klappt die Kopie zwei Tage lang nicht, wird **Backup** oben im Status rot und steht mit in der Erinnerung per E-Mail. Bei Nextcloud lautet die Adresse `https://deine-cloud/remote.php/dav/files/BENUTZER/Ordner/`, als Passwort am besten ein App-Passwort.

**Backup jetzt** macht sofort ein Backup, z. B. vor einem Update. Während eines Backups kannst du normal weiterarbeiten, im Backup steht der Stand vom Beginn. Unter **Vorhandene Backups** kannst du jedes herunterladen, löschen oder **einspielen**.

**Einspielen** setzt ganz Layra auf den Stand des Backups zurück. Alles, was danach dazukam, ist dann weg. Layra sichert den jetzigen Stand vorher als eigenes Backup („vor Wiederherstellung“), du kannst also zurück. Die Backup-Einstellungen dieses Servers bleiben, wie sie sind. Mit **Backup-Datei einspielen…** lädst du eine ZIP-Datei von deinem Rechner hoch, z. B. nach einem Umzug auf einen neuen Server.

Mit dem Backup kommen auch die Benutzer, Passwörter und die Zwei-Faktor-Anmeldung von damals zurück. Sieh danach unter **Benutzer** nach, ob sie noch an ist.

Das Backup enthält Kundendaten und Zugangsdaten (eBay, E-Mail). Bewahre es so sicher auf wie den Server selbst.

### Daten zurücksetzen

Hast du Layra mit erfundenen Aufträgen und Artikeln ausprobiert, räumst du sie hier in einem Rutsch weg. **Daten zurücksetzen…** (ganz unten in den Einstellungen) zeigt alle Bereiche mit der Zahl der Einträge:

- Aufträge, Anfragen und Rechnungen
- Drucke
- Filamentlager
- Verpackungsmaterial
- Trocknungen
- Artikel und Inventar
- Modell-Bibliothek
- Rabattcodes
- Filamenttypen (nicht vorausgewählt, weil es Vorlagen sind)
- Farben im Shop (nicht vorausgewählt)

**Das bleibt immer:** alle Einstellungen, Firmendaten und Logo, Benutzer, API-Tokens, Drucker, Trockner, Strommessgeräte, Materialien, Versandarten und die Verbindungen zu Shop, eBay, Etsy und E-Mail. Auch ein gerade laufender Druck und eine laufende Trocknung bleiben.

- Bereiche ohne Haken bleiben unverändert. Löschst du nur die Drucke, behalten die Spulen ihr jetziges Gewicht. Löschst du nur die Aufträge, behalten die Artikel ihren Bestand.
- Laufende Angebote bei eBay und Etsy und eBay-Gutscheine beendet Layra vorher. Klappt das nicht, löscht Layra nichts, außer du setzt den Haken **auch löschen, wenn sich ein Angebot nicht beenden lässt**.
- **Hast du schon echte Rechnungen verschickt, lass Aufträge und Rechnungen stehen:** Du musst sie aufbewahren.
- Vorher macht Layra ein Backup („vor Zurücksetzen“). Spielst du es ein, ist alles wieder da. Es wird wie jedes andere Backup irgendwann aufgeräumt. Lade es herunter, wenn du es länger brauchst.

### E-Mail

Die Daten bekommst du von deinem Mail-Anbieter (SMTP-Server, Port, Benutzername, Passwort).

| Feld | Bedeutung |
| --- | --- |
| SMTP-Server, Port, Verschlüsselung | z. B. Port 587 mit STARTTLS oder Port 465 mit SSL/TLS |
| Benutzername, Passwort | Zugang zum Postfach. Das gespeicherte Passwort wird nicht angezeigt, ein leeres Feld behält es |
| Absendername, Absenderadresse | so erscheinen die Mails beim Kunden |
| Benachrichtigungen an | wohin Hinweise auf neue Anfragen, Bestellungen, Drucke und fast leere Spulen gehen, dazu die Erinnerungen (leer = Absenderadresse) |
| Shop-Anfrage ist eingegangen | Eingangsbestätigung mit unverbindlichem Preis an den Kunden |
| Zahlung ist da, Druck läuft, Druck ist fertig, Paket ist unterwegs | E-Mails an den Kunden zum Stand des Auftrags (Standard: alle an, siehe Aufträge → E-Mails) |
| Über neue Anfragen benachrichtigen | Mail an dich, mit der 3D-Datei im Anhang (bis 20 MB; lehnt der Mailserver sie ab, kommt die Mail ohne Datei) |
| Über neue eBay- und Etsy-Bestellungen benachrichtigen | Mail an dich mit Artikeln, Betrag, Zahlungsstand und Lieferadresse, spätestens gut 10 Minuten nach der Bestellung (so oft fragt Layra eBay und Etsy ab). Klappt der Versand nicht, versucht Layra es mehrmals erneut |
| Benachrichtigen, wenn beim Drucken eine Spule fast leer wird | Mail an dich mit Spule, Rest, Druck und Drucker, etwa eine Minute nachdem der Rest die Grenze erreicht (siehe Lager → Restmenge und Nachwiegen) |
| Mail bei fast leerer Spule ab (g) | ab welchem Rest diese Mail kommt (Standard: 80) |
| Benachrichtigen, wenn ein Druck stehen bleibt oder fehlschlägt | Mail an dich mit Druck, Drucker, Auftrag und der Meldung des Druckers (Standard: an). Sie kommt, wenn ein Druck 5 Minuten angehalten ist oder Layra 15 Minuten nichts mehr vom Drucker hört, und etwa eine Minute nachdem er fehlgeschlagen oder ohne Ergebnis zu Ende gegangen ist. Brichst du selbst ab, kommt keine |
| Benachrichtigen, wenn ein Druck fertig ist | Mail an dich, etwa eine Minute nach dem Ende (Standard: aus) |
| Benachrichtigen, wenn ein Kunde antwortet | Mail an dich mit seinem Text. Geht nur raus, wenn unter **Benachrichtigungen an** eine andere Adresse steht als die des Postfachs |
| Kopie (BCC) an mich | jede Mail an Kunden auch an dich |
| Mich erinnern, wenn unter „Zu tun“ noch etwas auf mich wartet | Mail mit allem, was offen ist, höchstens einmal am Tag (Standard: an, siehe Aufträge → Erinnerung per E-Mail) |
| Erinnern alle (Tage) | Abstand bei Dingen, die nicht eilen (Standard: 3) |
| Frühestens um (Uhr) | ab wann die Erinnerung kommt (Standard: 8) |
| Adresse von Layra | macht aus den Aufträgen in den Mails an dich Links. Vorgeschlagen ist die Adresse, unter der du Layra gerade geöffnet hast. Sie gilt, sobald du speicherst |

**Antworten von Kunden lesen** (optional): Trag den IMAP-Server deines Postfachs ein, dann zeigt Layra auch, was hereinkommt (siehe Aufträge → Antworten von Kunden). Benutzername und Passwort nimmt Layra von oben, wenn du sie leer lässt. Es muss das Postfach der Absenderadresse sein.

| Server | Was du einträgst |
| --- | --- |
| Ondura Server | derselbe Name wie beim SMTP-Server, Port 993 mit SSL/TLS. Mit Zwei-Faktor-Anmeldung brauchst du ein App-Passwort |
| Exchange im eigenen Haus | der Name des Servers, Port 993. Die beiden IMAP-Dienste sind dort ab Werk aus und müssen erst gestartet werden |
| andere Anbieter | IMAP-Server und Port stehen in der Hilfe des Anbieters |

**Postfach testen** speichert die Einstellungen und holt gleich die ersten E-Mails. Klappt der Abruf später nicht mehr, wird **Postfach** oben im Status rot. Microsoft 365 lässt die Anmeldung mit Passwort nicht zu und geht daher nicht.

Mit **Testmail senden** prüfst du die Einstellungen. Solange kein Konto eingerichtet ist, verschickt Layra nichts und die Knöpfe „per Mail“ fehlen.

### Automatik

Was Layra bei Aufträgen von selbst macht:

| Feld | Bedeutung |
| --- | --- |
| Drucke am Dateinamen erkennen | ordnet startende Drucke dem Auftrag zu und setzt ihn auf „in Arbeit“ (Standard: an) |
| Fertige Drucke von Artikeln einlagern | bucht nach einem gelungenen Druck die **Stück je Druck** des Artikels ein, eBay bekommt den neuen Bestand (Standard: an) |
| Angebote beenden, wenn sie abgelaufen sind | beendet das eBay-Angebot und storniert den Auftrag, sobald die Gültigkeit aus Firma & Rechnung vorbei ist (Standard: an). Das eBay-Angebot beendet Layra nach spätestens 28 Tagen in jedem Fall, damit eBay keine zweite Gebühr berechnet. Ausgeschaltet bleibt nur der Auftrag offen und steht unter „Zu tun“, ebenso eines, das vor Version 2.55 verschickt wurde |
| Kunden an offenes Angebot erinnern nach (Tage) | eine einzige E-Mail je Angebot (Standard: 7, mit 0 schreibt Layra nicht) |
| Anfrage beantworten innerhalb von (Werktage) | Frist für neue Anfragen unter „Zu tun“ (Standard: 2) |
| Versand nach dem Kauf innerhalb von (Werktage) | Frist für den Versand, wenn eBay keine nennt (Standard: 3) |
| Feiertage in | Bundesland, dessen Feiertage bei diesen Fristen nicht als Werktag zählen (Standard: Saarland) |
| Shop-Anfragen ohne Kauf löschen nach (Tage) | löscht sie mit Dateien, Mails und Adresse (Standard: 180, frühestens nach 30, mit 0 nie) |

Die Erinnerung an das Angebot verschickt Layra nur zwischen 9 und 19 Uhr. Als Werktage zählen Montag bis Samstag ohne Feiertage. Angebote gehen nie von selbst raus, außer du hast unter Einstellungen → eBay das automatische Einstellen gewählt.

### Shop-Anbindung

- **Shop-Adresse für Layra**: Darüber prüft Layra für den **Systemstatus** oben rechts, ob der Shop erreichbar ist (Abfrage von `/health.php`). Laufen Shop und Layra auf demselben Server, darf das eine interne Adresse sein, z. B. `http://192.168.1.20:8080`. Leer lassen geht auch, dann zeigt Layra nur, wann der Shop sich zuletzt gemeldet hat.
- **Öffentliche Shop-Adresse für Kunden**: z. B. `https://www.example.de`. Sie steht als Link zur Statusseite in den E-Mails an den Kunden und muss mit `https://` anfangen. Ist die Adresse für Layra schon öffentlich, kannst du das Feld leer lassen. Fehlt beides, geht die Mail ohne diesen Link raus.
- **Zugang**: Der Shop meldet sich mit einem **API-Token** mit Berechtigung **Shop** an (siehe API-Tokens). Ein früher hier erzeugter Token wurde beim Update als „Shop (bisheriger Token)“ übernommen und gilt weiter.
- **Farbe auf Lager ab (g Rest)**: So viel Rest muss mindestens eine Spule haben, damit eine Farbe im Shop als auf Lager gilt. Welche Farben der Shop anbietet, legst du unter **Lager → Farben im Shop** fest.
- **Arbeitszeit je Anfrage**: Zeit für Prüfen, Slicen und Verpacken, mit dem ersten Stück und der ersten Druckplatte. Alle Arbeitszeiten werden mit dem Stundensatz berechnet.
- **Arbeitszeit fürs zweite Stück**: Ablösen, Nachbearbeiten und Kontrollieren (Standard 15 Minuten, zwei Stück kosten damit fast doppelt so viel wie eins). Dieselbe Zeit zählt für das erste Stück jeder weiteren Datei. Bei mehr Stück geht es je Stück schneller: Das 10. zählt noch ein Drittel davon, das 100. etwa ein Zehntel.
- **Arbeitszeit je weitere Druckplatte**: Abräumen, Reinigen und den nächsten Druck starten (Standard 5 Minuten). Wie viele Platten es werden, schätzt Layra aus der Größe des Modells und der **Max. Größe**.
- **Höchste Stückzahl im Shop**: Mehr Stück kann ein Kunde im Shop nicht anfragen (Standard 500), bei mehreren Dateien zählen alle zusammen. In Layra selbst, also in Aufträgen und im Kalkulator, gilt diese Grenze nicht.
- **Aufschlag je weitere Farbe**: kommt bei mehrfarbigen Dateien einmal je Datei und zusätzlicher Farbe auf den Richtpreis (Standard 0,50 €, 0 = kein Aufschlag).
- **Mindestpreis** und **Preisspanne ±**: Der Kunde sieht den Richtpreis als Spanne, nie unter dem Mindestpreis.
- **Max. Größe**: größtes Teil, das deine Drucker schaffen (in beliebiger Lage).
- **Wandstärke**: Wände, Boden und Deckel werden voll gerechnet, das Innere mit der Füllung der Qualität.
- **Preis ohne Spule**: Preis pro kg, wenn für ein Material keine Spule mit Preis im Lager ist.
- **Qualitäten**: Name (deutsch und englisch), Schichthöhe, Füllung, **Aufschlag** und **Durchsatz** in Gramm pro Stunde. Die Schichthöhe steht im Shop hinter dem Namen.
- **Aufschlag (%)**: Kommt auf den fertigen Preis, mit Minus wird es günstiger, aber nie unter den Mindestpreis (Standard: Entwurf −10 %, Fein +25 %). Ohne ihn macht die Qualität kaum einen Unterschied, weil eine Stunde Druckzeit nur Strom und Verschleiß kostet. Sollen lange Drucke insgesamt teurer werden, erhöhst du **Wartung / Verschleißteile (€/h)** unter Einstellungen → Kosten. Das gilt dann auch für Artikel und den Kalkulator.
- **Durchsatz**: Daraus ergibt sich die geschätzte Druckzeit: Gramm ÷ Durchsatz, dazu 6 Minuten je Druckplatte fürs Aufheizen. Eine Schicht zählt mindestens 8 Sekunden, weil der Drucker bei kleinen Teilen langsamer wird, damit sie abkühlen kann.
- **Gelerntes Tempo**: Layra lernt aus deinen Drucken, wie viel Gramm pro Stunde deine Drucker wirklich schaffen, getrennt nach Material und Schichthöhe. Gezählt werden nur fertige Drucke ab 30 Minuten und 20 g, und davon die neuesten. Mehrfarbdrucke zählen nicht, weil die Farbwechsel Zeit kosten. Ab 3 Drucken mit demselben Material und derselben Schichthöhe gilt deren Durchschnitt. Gibt es davon noch zu wenige, rechnet Layra aus anderen Drucken um: zuerst aus denen mit demselben Material, dann aus denen mit derselben Schichthöhe, dann aus allen. Dabei bleibt das Verhältnis der Qualitäten so, wie du den Durchsatz eingetragen hast. Ein Beispiel: Fein 8 g/h und Standard 14 g/h, gelernt sind 28 g/h für Standard, dann gilt für Fein 16 g/h. Drucke ohne bekannte Schichthöhe zählen als „Standard“, bis es genug andere gibt. Manche Materialien lassen sich nur langsam drucken: Bei TPU rechnet Layra höchstens mit 14 g/h, bei ABS und ASA mit 26 g/h, bis es eigene Drucke damit gibt. Ohne Haken bei **Lernen** gilt für die Qualität fest dein eingetragener Wert.

### Benutzer

Alle Konten, die sich an Layra anmelden dürfen, mit der letzten Anmeldung. **+ Benutzer** legt ein Konto an, **Passwort ändern** setzt ein neues Passwort, **Löschen** entfernt ein Konto (dich selbst und den letzten Benutzer nicht).

**Deine Zwei-Faktor-Anmeldung** schaltet jeder für sich ein:

1. Auf dem Handy eine Authenticator-App installieren, falls du noch keine hast (z. B. Google Authenticator, Microsoft Authenticator, 2FAS oder Aegis).
2. **Einrichten** klicken, das Bild mit der App scannen und den Code eintippen, den die App anzeigt. Bist du mit dem Handy selbst in Layra, tippst du statt zu scannen auf **direkt in die App**.
3. Die **10 Ersatzcodes** speichern oder ausdrucken. Jeder gilt einmal, für den Fall, dass dein Handy weg ist. Layra zeigt sie nur dieses eine Mal. Leg sie nicht nur auf dem Handy ab.

Ab dann fragt Layra bei jeder Anmeldung nach dem Code, auch zu Hause. Auf den anderen Geräten wirst du beim Einschalten abgemeldet.

- **Anderes Handy** richtet die App auf einem neuen Gerät ein, die alte gilt dann nicht mehr. **Neue Ersatzcodes** ersetzt die alten. **Ausschalten** geht auch, dann kommst du aber nur noch aus deinem eigenen Netz in Layra.
- Jeder Code gilt etwa eine Minute und nur einmal. Stimmt er nie, geht meist die Uhr auf Handy oder Server falsch.
- Nach 20 falschen Codes hintereinander hilft nur noch ein Ersatzcode. Wer so weit kommt, kennt dein Passwort. Layra sagt es dir bei der nächsten Anmeldung, ändere dann dein Passwort.

**Wo du angemeldet bist** zeigt alle Geräte mit Browser, Adresse und Tag der letzten Nutzung. Kennst du eins nicht oder hast du eins verloren, klick auf **Abmelden** und ändere dein Passwort.

### API-Tokens

Zugänge für andere Programme, zum Beispiel den Shop:

- **Shop**: darf nur die Shop-Schnittstelle nutzen (Materialien, Richtpreis, Anfragen anlegen, Anfragestatus, Artikel bei eBay und Etsy samt Bildern).
- **Admin**: darf fast alles, was ein angemeldeter Benutzer darf, auch Backups herunterladen und Daten zurücksetzen. Nur Benutzer und Tokens verwalten und Backups einspielen darf er nicht. Nur für Programme, denen du voll vertraust.

**+ Token erzeugen**: Name und Berechtigung wählen. Der Token wird **nur einmal** angezeigt, kopiere ihn sofort (Layra speichert nur einen Fingerabdruck). In der Liste siehst du den Anfang des Tokens und wann er zuletzt benutzt wurde. **Widerrufen** sperrt ihn sofort. Programme schicken den Token als `Authorization: Bearer …`. Name und Passwort eines Benutzers (HTTP-Basic) gehen auch, aber nicht mehr, sobald er die Zwei-Faktor-Anmeldung eingeschaltet hat.

### eBay

Mit eBay verbunden verwaltest du in Layra deine Custom-Angebote, deine Artikel auf eBay (siehe Artikel) und die eBay-Bestellungen (siehe Aufträge). Damit Layra das darf, brauchst du einmalig Schlüssel aus dem eBay-Entwicklerprogramm.

1. Auf **developer.ebay.com** mit deinem eBay-Konto ein Entwicklerkonto anlegen (kostenlos, die Freischaltung kann ein bis zwei Tage dauern).
2. Unter **Application Keys** einen **Production**-Schlüsselsatz erzeugen (für Tests zuerst **Sandbox**). Der Production-Satz bleibt gesperrt, bis du die Löschmeldungen eingerichtet hast (siehe **Löschmeldungen von eBay** weiter unten). Beantrage dort keine Ausnahme: Sie gilt nur für Programme, die keine Daten von eBay speichern, Layra speichert aber Name und Adresse der Käufer.
3. Notiere **App ID (Client ID)** und **Cert ID (Client Secret)**.
4. Unter **User Tokens → Get a Token from eBay via Your Application** eine **eBay Redirect URL** anlegen. Bei **Your auth accepted URL** trägst du eine beliebige https-Seite ein, zum Beispiel deine Shop-Adresse. Der angezeigte Name (sieht aus wie `Niklas_Linz-NiklasLi-Layra-abcdefg`) ist der **RuName**.
5. In deinem eBay-Verkäuferkonto unter **Verkaufen → Geschäftsrichtlinien** je eine Zahlungs-, Rücknahme- und Versandrichtlinie anlegen (falls noch nicht vorhanden).

In Layra unter **Einstellungen → eBay**:

- **Umgebung** (Live oder Sandbox), **App ID**, **Cert ID** und **RuName** eintragen und **Speichern**.
- **Mit eBay verbinden**: Ein neuer Tab öffnet eBay. Anmelden und zustimmen. Danach landest du auf der Seite aus Schritt 4. Kopiere die **ganze Adresse** aus der Adresszeile (sie enthält `code=…`) in das Feld in Layra und klicke **Verbinden**. Der Code gilt nur 5 Minuten. Die Verbindung hält 18 Monate, danach einfach neu verbinden.
- **Richtlinien laden**, die drei Richtlinien auswählen, oder **Mit eBay abgleichen**. Die **Standard-Versandrichtlinie** gilt nur für Artikel und Aufträge ohne Versandart, sonst nimmt Layra die Richtlinie der Versandart.
- Nur in der **Sandbox**: Neue Sandbox-Testbenutzer haben keine Geschäftsrichtlinien, und die Sandbox-Seiten von eBay dafür funktionieren nicht zuverlässig. **Sandbox-Richtlinien anlegen** schaltet die Richtlinien für den verbundenen Testbenutzer frei, legt je eine Test-Richtlinie für Zahlung, Rücknahme und Versand an (sofern noch keine da ist) und wählt sie aus. Meldet eBay fehlende Berechtigung, trenne die Verbindung und verbinde neu (Verbindungen vor Layra 2.16.2 dürfen keine Richtlinien anlegen).
- **Kategorie für Sonderanfertigungen**: Tippe einen Suchbegriff oder die Nummer einer eBay-Kategorie ein. Sie gilt für die Angebote aus Aufträgen und für Artikel ohne eigene Kategorie. In der Sandbox findet eBay nur Beispielkategorien.
- **Artikelstandort**: PLZ, Ort und Land, von wo du versendest.
- **Titel**: Vorlage mit `{kunde}` (Vorname und erster Buchstabe des Nachnamens), `{titel}` (Auftragstitel ohne „Anfrage:“) und `{nr}` (Auftragsnummer, z. B. A-20261225-48213). eBay erlaubt 80 Zeichen, Layra kürzt.
- **Artikelmerkmale**: gelten für alle Angebote, zum Beispiel `Marke: Markenlos`. Für die Pflichtmerkmale der gewählten Kategorie zeigt Layra eigene Felder. Material und Farbe trägt Layra bei Sonderanfertigungen selbst aus dem Auftrag ein. Weitere Merkmale schreibst du eins pro Zeile dazu, mehrere Werte trennst du mit `|`.
- **Farbe der Beschreibungen** und **Dein Logo mit Firmennamen über jede Artikelbeschreibung setzen**: das Aussehen der Artikelbeschreibungen bei eBay (siehe Beschreibung gestalten).
- **Über uns**: ein kurzer Text über dich, der bei eBay unter jeder Artikelbeschreibung steht. `{firma}` und `{ort}` ersetzt Layra durch die Angaben aus **Firma & Rechnung**. Leerzeile, `- ` und `**fett**` gehen wie in der Beschreibung. Ohne Text fällt der Abschnitt weg. Laufende Angebote bekommen den neuen Text, wenn du den Artikel das nächste Mal speicherst. Links und Kontaktdaten gehören nicht hinein, das verbietet eBay.
- **Herstellerangaben in jedes Angebot schreiben** (Standard an): Die EU-Produktsicherheitsverordnung verlangt, dass im Angebot steht, wer den Artikel herstellt und wie man ihn erreicht. Bei selbst gedruckten Teilen bist das du. Layra nimmt Firmenname, Inhaber, Anschrift und E-Mail aus **Firma & Rechnung** und zeigt unter dem Haken, was im Angebot steht. Fehlt dort etwas, schickt Layra keine Herstellerangaben mit. Laufende Angebote bekommen sie beim nächsten Speichern des Artikels.
- **Automatisch einstellen**:
  - *nie*: nur mit dem Knopf im Auftrag.
  - *beim Senden des Angebots per Mail* (Standard): Der Haken im Mail-Fenster ist schon gesetzt.
  - *sofort bei neuer Shop-Anfrage*: Layra stellt jede passende Anfrage direkt zum Richtpreis ein. Der Kunde bekommt den Link in der Eingangsbestätigung („Wenn du gleich zum voraussichtlichen Preis bestellen möchtest …“). Das ist bequem, aber ungeprüft: Der Preis ist nur geschätzt. Anfragen, die nicht in den Bauraum passen, werden nicht eingestellt.
- **Versand-Positionen nicht in den eBay-Preis**: an lassen, wenn deine Versandrichtlinie den Versand berechnet.
- **Für jede eBay-Bestellung automatisch eine Rechnung schreiben**: siehe Aufträge → eBay-Bestellungen.
- **Diese Rechnung automatisch per Mail an den Käufer schicken**: siehe Rechnungen → Rechnung per Mail.

Unter der Karte steht, wann Layra zuletzt Bestellungen und Verkäufe abgerufen hat (alle 10 Minuten). **Bestellungen jetzt abrufen** holt sie sofort.

**Von der Sandbox auf das echte eBay umstellen**: Layra legt Schlüssel, Verbindung, Richtlinien, Kategorien, Angebote und Gutscheine der Sandbox beiseite und fängt auf dem echten eBay neu an. Stellst du zurück, ist dort alles wieder wie vorher.

1. Trag die Production-Schlüssel ein, stell die Umgebung auf **Live** und speichere.
2. Klick auf **Mit eBay verbinden** und melde dich mit deinem echten Verkäuferkonto an.
3. Klick auf **Mit eBay abgleichen** und geh Versandarten, Zahlung und Rücknahme durch (siehe Artikel → Versandarten).
4. Wähl die **Kategorie für Sonderanfertigungen** neu und speichere.
5. Schalte bei jedem Artikel, den du verkaufen willst, **Bei eBay anbieten** ein. eBay schlägt zum Namen eine Kategorie vor. Prüf sie und füll die Pflichtmerkmale aus. Vorher stellt Layra nichts ein, es entstehen also keine Gebühren.
6. Soll ein Rabattcode auch bei eBay gelten, setz den Haken **Auch bei eBay einlösbar** wieder.
7. Der Shop hat einen eigenen Zugang zu eBay. Trag in seiner `config.php` unter `ebay` ein: bei `environment` das Wort `live`, bei `client_id` und `client_secret` die Production-Schlüssel und bei `seller` deinen Verkäufernamen. Bis dahin zeigt er keine eBay-Artikel, und im Systemstatus steht beim Shop „anderes eBay“.

Testbestellungen und Testrechnungen bleiben und zählen in der Übersicht als Umsatz. Entferne sie am besten schon vor dem Umstellen unter **Einstellungen → Daten zurücksetzen** und lass dort nur den Haken bei **Aufträge, Anfragen und Rechnungen**. Echte Anfragen aus dem Shop wären dann auch weg. Testkäufe haben den Bestand der Artikel verringert, prüf ihn, bevor du sie anbietest.

**Löschmeldungen von eBay**: Löscht jemand sein eBay-Konto, meldet eBay das allen Programmen, die Daten von eBay speichern. Layra entfernt dann, was es über diesen Käufer weiß. Die Meldungen kommen beim Shop an, der sie an Layra weiterreicht. Unter **Shop-Anbindung** muss deshalb die öffentliche Shop-Adresse stehen.

1. In Layra unter **Einstellungen → eBay** stehen bei **Löschmeldungen von eBay** die Adresse (**Notification Endpoint**) und der **Verification Token**. Ein Klick kopiert sie.
2. Auf developer.ebay.com unter **Application Keys** neben der App ID des Production-Satzes auf **Notifications** gehen und **Marketplace Account Deletion** wählen.
3. Ist dort die Ausnahme eingeschaltet („Not persisting eBay data“), ausschalten.
4. Deine E-Mail-Adresse eintragen und speichern. Dann Adresse und Token aus Layra eintragen und speichern. eBay prüft die Adresse dabei sofort.
5. Sind App ID und Cert ID in Layra eingetragen und steht die Umgebung auf **Live**, mit **Send Test Notification** eine Testmeldung schicken. In Layra steht danach „Letzte Meldung“ mit Datum.

- Gelöscht werden Name, Adresse, E-Mail, eBay-Name, Nachricht, Sendungsnummer und Versandlabel, auch im Mail-Protokoll. Was du selbst in die Notiz geschrieben hast, bleibt stehen.
- **Rechnungen bleiben** mit Name und Anschrift, weil das Steuerrecht das verlangt. Nur die E-Mail-Adresse verschwindet.
- Ist ein Auftrag noch offen, wartet Layra, bis er abgerechnet oder storniert ist, höchstens 30 Tage.
- In Backups stehen die Daten, bis Layra das Backup aufräumt. Spielst du eins ein, löscht Layra sie danach gleich wieder.
- Ist Layra gerade aus, schickt eBay die Meldung später noch einmal. Kommt länger als einen Tag nichts durch, schreibt eBay dir eine E-Mail.

**eBay-Gebühren (nur intern)**: Damit der Gewinn stimmt, zieht Layra die eBay-Gebühren in Aufträgen und Artikeln ab. Sie stehen nie auf einer Rechnung.

- **Verkäuferkonto**: *gewerblich* setzt die eBay.de-Gebühren seit 1. Juli 2026 ein: **14 %** Verkaufsprovision auf den Gesamtbetrag inkl. Versand (z. B. Verschiedenes, Bastel- & Künstlerbedarf, Möbel & Wohnen; Garten & Terrasse und Heimwerker 13 %) plus **0,35 €** je Bestellung, über 10 € **0,45 €**. *privat* setzt alles auf 0, private Verkäufer in Deutschland zahlen keine Verkaufsgebühren.
- Die Werte kannst du ändern, zum Beispiel wenn deine Kategorie einen anderen Satz hat oder eBay die Gebühren ändert. Darunter siehst du, was eine Bestellung über 20 € kosten würde.
- **Angebotsgebühr je Monat**: ohne eBay-Shop **0,35 €** je Festpreisangebot, beim Einstellen und bei jeder monatlichen Verlängerung. Layra zieht sie in der Übersicht ab, nicht beim einzelnen Auftrag.
- **Umsatzsteuer auf die Gebühren**: Layra schlägt **19 %** auf alle Werte auf, weil eBay seine Gebühren ohne Mehrwertsteuer angibt. Aus 14 % werden so 16,66 %, aus 0,35 € je Angebot 0,42 €. Das gilt auch im Kalkulator und für die Preisschätzung im Shop. Zeigt deine erste eBay-Abrechnung, dass die Steuer in den Beträgen schon drin ist, trag **0** ein.
- **Alles läuft über eBay** (Standard an): Layra schätzt die Gebühr bei jedem Auftrag und zieht sie vom Gewinn ab, auch bevor er bei eBay steht, zum Beispiel bei einer frischen Shop-Anfrage. Grundlage ist die Summe des Auftrags; hat er keine Versandposition, rechnet Layra die günstigste Versandart dazu (der Käufer zahlt den Versand bei eBay). In der Artikelliste gilt das für alle Artikel. Stornierte Aufträge zählen keine Gebühr. Ausgeschaltet nur bei eBay-Bestellungen und laufenden eBay-Angeboten.
- Bei eBay-Bestellungen nimmt Layra die echten Gebühren, sobald eBay sie mit der Bestellung meldet. Zusatzoptionen und Auslandsgebühren rechnet Layra nicht mit.
- In der Artikelliste zeigt die Spalte **Gewinn** bei Artikeln auf eBay den Gewinn nach den geschätzten Gebühren (auf Preis + Versandart).

### Etsy

Mit Etsy verbunden stellt Layra Artikel in deinen Etsy-Shop (siehe Artikel) und holt die Etsy-Bestellungen ab (siehe Aufträge). Dafür brauchst du einmalig eine eigene Etsy-App:

1. Auf **etsy.com/developers** mit deinem Etsy-Konto anmelden und unter **Your Apps → Create a New App** eine App anlegen (Name z. B. „Layra“, Zweck: eigene Shopverwaltung). Etsy prüft neue Apps, das kann ein paar Tage dauern.
2. Notiere **Keystring** (API-Key) und **Shared Secret**.
3. Bei der App unter **Callback URLs** eine https-Adresse eintragen. Ist Layra unter einer eigenen https-Adresse erreichbar, nimm `https://<deine-layra-adresse>/etsy/callback`, dann verbindet Layra sich nach der Anmeldung selbst. Sonst geht jede https-Seite, zum Beispiel `https://mirras-printlab.de/etsy`. Die Seite muss nicht existieren, du kopierst nur die Adresse zurück.
4. In deinem Etsy-Shop-Manager ein **Versandprofil** und ein **Bearbeitungsprofil** (Bearbeitungszeit) anlegen, falls noch nicht vorhanden, gern auch eine Rückgaberichtlinie.

In Layra unter **Einstellungen → Etsy**:

- **API-Key**, **Shared Secret** und **Callback-URL** (genau wie bei Etsy, Groß- und Kleinschreibung und Schrägstrich am Ende zählen) eintragen und **Speichern**.
- **Mit Etsy verbinden**: Ein neuer Tab öffnet Etsy. Anmelden und Zugriff erlauben. Zeigt die Callback-URL auf Layra, bist du danach wieder in Layra und verbunden. Sonst kopierst du die **ganze Adresse** aus der Adresszeile (sie enthält `code=…`) in das Feld in Layra und klickst **Verbinden**. Layra merkt sich deinen Shop. Die Verbindung erneuert sich bei jedem Abgleich selbst, solange Layra läuft. War Layra länger als 90 Tage aus, einfach neu verbinden.
- **Shop-Daten laden**, dann **Versandprofil**, **Rückgaberichtlinie** (optional) und **Bearbeitungsprofil** wählen.
- **Standard-Kategorie**: **Suchen …** öffnet die Etsy-Kategorien, tippe zum Beispiel „Vase“ und wähle die passende.
- **Hergestellt von** und **Hergestellt**: Angaben, die Etsy bei jedem Artikel verlangt. Für eigene 3D-Drucke passt „mir“ und „auf Bestellung“.
- **Tags für alle Artikel**: kommen zu den Tags jedes Artikels dazu.
- **Für jede Etsy-Bestellung automatisch eine Rechnung schreiben**: siehe Aufträge → Etsy-Bestellungen.
- **Diese Rechnung automatisch per Mail an den Käufer schicken**: siehe Rechnungen → Rechnung per Mail.

**Etsy-Gebühren (nur intern)**: Etsy meldet keine Gebühren je Bestellung, Layra schätzt sie für den Gewinn. Voreingestellt sind die Werte für Verkäufer in Deutschland (Stand 2026): **6,5 %** Transaktionsgebühr auf den Gesamtbetrag inkl. Versand, Zahlungsabwicklung **4 % + 0,30 €**, Einstellgebühr **0,18 €** (0,20 USD) je verkauftem Stück, weil sich das Angebot nach jedem Verkauf verlängert, und **19 %** Umsatzsteuer auf die Etsy-Gebühren (nicht auf die Zahlungsabwicklung). Die Umsatzsteuer berechnet Etsy, wenn bei Etsy keine USt-IdNr. hinterlegt ist; als Kleinunternehmer kannst du sie nicht als Vorsteuer abziehen. Hast du eine USt-IdNr. bei Etsy hinterlegt, rechnet Etsy ohne Umsatzsteuer ab, du schuldest sie aber selbst ans Finanzamt (Reverse-Charge); dann lass die 19 % stehen. Prüfe die Werte mit deiner ersten Etsy-Rechnung. Die einmalige Einstellgebühr beim ersten Einstellen, Etsy Ads und Offsite Ads rechnet Layra nicht mit.

Unter der Karte steht, wann Layra zuletzt Bestellungen abgeholt hat. **Bestellungen jetzt abrufen** holt sie sofort und gleicht die Artikel ab.

### KI-Texte und Bilder

Hier richtest du die Texterstellung für Artikel ein (siehe Artikel → Texte mit KI erstellen).

- **Anbieter**: *OpenAI* (ChatGPT) oder *Anthropic* (Claude), bei *aus* meldet der Knopf nur, dass noch nichts eingerichtet ist.
- **API-Schlüssel**: Du brauchst einen API-Zugang, ein ChatGPT- oder Claude-Abo reicht nicht. OpenAI: auf **platform.openai.com** anmelden, Guthaben aufladen, unter **API keys** einen Schlüssel erzeugen. Claude: auf **console.anthropic.com** anmelden, Guthaben aufladen, unter **API Keys** einen Schlüssel erzeugen. Abgerechnet wird pro Text, typisch sind wenige Cent. Layra speichert beide Schlüssel, du kannst also jederzeit wechseln. Gespeicherte Schlüssel werden nie wieder angezeigt; leer lassen behält sie, `-` eintragen und speichern löscht einen.
- **Modell**: leer = Standard (OpenAI `gpt-6.2-sol`, Claude `claude-opus-5-5`). Günstiger geht es zum Beispiel mit `gpt-6-luna` oder `claude-haiku-5-5`.
- **Modell für Hintergründe von Bildern** und **Qualität**: für Artikel → Bilder mit neuem Hintergrund. Bilder erzeugt nur OpenAI, der OpenAI-Schlüssel wird dafür also auch gebraucht, wenn die Texte von Claude kommen. Leer = `gpt-image-2.6-flare` für Hintergründe und `gpt-image-2.6-sunburst` für das Überarbeiten als Foto. Trägst du ein Modell ein, gilt es für beides. Verlangt OpenAI eine bestätigte Organisation, erledigst du das auf **platform.openai.com** unter **Settings → Organization**.
- **Vor-Prompt**: die Anweisungen an die KI. Der Standard schreibt natürlich und ohne Werbesprache für eBay.de, mit Du-Ansprache, Eckdaten, Hinweisen zum 3D-Druck („Gut zu wissen“) und Lieferumfang, ohne Links, Preise, Versandangaben, Emojis und Gedankenstriche. `{firma}` wird durch deinen Firmennamen ersetzt. Den Hinweis nach § 19 UStG und deinen Firmennamen hängt Layra beim Einstellen selbst an. Hast du den Text nicht geändert, bekommst du neue Standardtexte mit jedem Update von selbst. **Auf Standard-Prompt zurücksetzen** unter dem Feld holt den mitgelieferten Text zurück und speichert ihn sofort. Das Antwortformat (Titel höchstens 80 Zeichen, `## ` und `- `) gibt Layra immer selbst vor.
- **Vor-Prompt für den Infobrief**: die Anweisungen für den Brief im Paket (siehe Aufträge → Lieferschein, Rechnung und Infobrief).
- **Artikelbilder mitschicken**: bis zu vier Bilder je Text gehen an den Anbieter. Das macht die Texte genauer, kostet aber etwas mehr.

Was du an den Anbieter schickst: Name, Details, eBay-Texte, Merkmale, deine Wünsche, den Firmennamen und (wenn eingeschaltet) die Bilder, beim Infobrief Artikel, Menge und Material, bei Hintergründen nur die Beschreibung der Szene, den Blickwinkel und die Größe des Objekts, bei **Als echtes Foto** das fertige Bild und deine Wünsche. Name, Anschrift und Nachricht des Kunden gehen nie mit.

## Typische Abläufe

### Shop-Bestellung

1. **Aufträge → + Neuer Auftrag**, Kunde eintragen (oder früheren Kunden wählen), speichern.
2. **+ Artikel …** für jedes Produkt, Menge über **Bearbeiten** anpassen, **+ Versand**.
3. Drucken. Die Drucke kannst du zusätzlich über **+ Druck hinzufügen** verknüpfen, wenn du die echten Kosten sehen willst, oder den Artikelpreis stehen lassen.
4. **Rechnung schreiben**. Beim Verpacken druckst du sie mit Lieferschein und Infobrief zusammen aus und legst alles bei.
5. Ist die Zahlung da, im Ablauf **Geld ist da**.

### Kundenauftrag mit Angebot

1. **Aufträge → + Neuer Auftrag**, Titel und Kunde eintragen.
2. Die Druckdatei aus dem Slicer in den Ablauf ziehen. Layra legt die Position mit Preis und Kosten an. Oder du rechnest im **Kalkulator** und nimmst **Zu Auftrag hinzufügen**.
3. Preis prüfen, **Angebot senden**. Kauft der Kunde nicht bei eBay, **Kunde zahlt anders**.
4. Drucken. Layra ordnet den Druck zu und trägt die echten Kosten ein.
5. Verpacken, Lieferschein, Rechnung und Infobrief beilegen, übergeben oder verschicken. Rechnung und Nachrichten an den Kunden verschickt Layra.

### Anfrage aus dem Shop

Siehe Abschnitt „Shop-Anfragen“: prüfen, Druckdatei hineinziehen, Angebot senden, nach dem Kauf drucken und verschicken.

### eBay-Verkauf ab Lager

1. Unter **Zu tun** steht „Ware aus dem Lager holen“ mit dem Lagerort. Teil holen, **Geholt**.
2. Kontrollieren, einpacken, **Verpackt**.
3. Label bei eBay kaufen, das PDF in den Auftrag ziehen, drucken und aufkleben.
4. Paket abgeben, **Ist abgegeben**. Rechnung und Sendungsnummer erledigt Layra.

### Neuer Artikel bei eBay

1. Druckdatei, 3D-Modell und Fotos auf die Seite **Artikel** ziehen, auch von mehreren Artikeln auf einmal. Name, Kosten, Preis und Versandart stehen schon da, prüf sie kurz.
2. **Bei eBay anbieten** anhaken. Hast du noch nichts auf Lager, dazu **Auch ohne Vorrat anbieten**.
3. **✨ Mit KI ausfüllen** schreibt Titel und Beschreibung und füllt Kategorie und Artikelmerkmale aus. Durchlesen, **Speichern**. Das Angebot ist online.

### eBay-Verkauf ohne Vorrat

1. Unter **Zu tun** steht „Drucken“ mit Druckdatei, Zeit und Filament. Druck starten, Layra ordnet ihn dem Auftrag zu.
2. Ist er fertig: kontrollieren, einpacken, **Verpackt**. Was der Druck mehr ergeben hat, liegt danach im Bestand.
3. Weiter mit Label und Paket wie beim Verkauf ab Lager.

### Druck auf einem anderen Drucker

Im Auftrag **+ Manueller Druck**, Drucker eintippen, Zeit und Gramm eintragen, Spule wählen. Das Filament wird abgebucht, der Druck steht in der Druckliste und als Position im Auftrag.

## So rechnet Layra

**Filament**: verbrauchte Gramm × Preis pro Gramm der Spule (Kaufpreis ÷ Nettogewicht). Snapmaker melden den Verbrauch in Millimetern, Layra rechnet mit Durchmesser und Materialdichte in Gramm um.

**Strom**: Leistung des Druckers × Druckzeit × Strompreis, plus Bauraumheizung. Mit Strommessgerät der gemessene Verbrauch. Die Heizung zählt mit ihrem eigenen Messgerät, sonst mit der gemeldeten oder der eingetragenen Nennleistung.

**Verschleiß**: (Anschaffungspreis ÷ Lebensdauer + Wartung pro Stunde) × Druckzeit.

**Preisvorschlag**: (Filament + Strom + Verschleiß) × (1 + Marge).

**Kalkulator** zusätzlich: Fehldruck-Puffer (Prozent auf Filament, Strom und Verschleiß), Arbeitszeit × Stundensatz und Extras, danach die Marge.

**Gewinn eines Auftrags**: Summe − Kosten der Positionen − Verpackung − eBay-Gebühren (nur bei eBay-Bestellungen und laufenden eBay-Angeboten: Provision in % auf den Gesamtbetrag inkl. Versand + Fixgebühr je Bestellung, oder die echten Gebühren von eBay).

Alle Preise sind ohne Umsatzsteuer (Kleinunternehmerregelung).

## Drucker-Anbindung

- **Snapmaker U1** über snapmaker2mqtt. Verbrauch pro Druckkopf, RFID-Erkennung der Spulen, optional Panda-Breath-Werte.
- **AnkerMake M5 / M5C** über eufymake2mqtt. Ein Druckkopf, kein RFID: Spule beim ersten Mal auf der Seite Drucker wählen, danach nimmt Layra sie automatisch wieder. Ausgeschaltete Drucker senden nichts. Sie gelten nach 10 Minuten ohne Nachricht als aus, ein laufender Druck wird nach 20 Minuten Funkstille abgeschlossen.
- **Alle anderen Drucker**: als **manueller Druck** eintragen.

Wenn deine eufymake2mqtt-Installation unter einem anderen Topic sendet (z. B. `ankermake2mqtt/…`), trage es in der config.yml unter `eufymake.topic` ein.

## Updates und Datensicherung

- **Update**: `sudo apt update && sudo apt upgrade`. Einstellungen, Lager, Aufträge und Rechnungen bleiben erhalten. Ist Layra beim Update im Browser noch offen, lädt es sich beim nächsten Klick im Menü selbst neu.
- **Datensicherung**: Layra macht automatisch Backups (siehe Einstellungen → Backups). Sie liegen in `/var/lib/layra/backups`. Richte die Kopie außer Haus per WebDAV ein, oder hol dir die ZIP-Dateien regelmäßig von dort ab. Vor einem Update lohnt sich **Backup jetzt**.
- **Log** bei Problemen: `journalctl -u layra -f`.

## Häufige Fragen

**eBay meldet einen Fehler beim Einstellen.** Die Meldung steht in der eBay-Karte des Auftrags. Fehlt ein Pflichtmerkmal der Kategorie, nennt Layra es dazu: Bei Aufträgen trägst du es unter Einstellungen → eBay ein, bei Artikeln im Artikel selbst. Sonst passt oft die Kategorie nicht, oder es fehlt ein Bild. Danach **Bei eBay einstellen** noch einmal klicken.

**„Verbinde Layra unter Einstellungen → eBay neu“.** Die Verbindung ist abgelaufen oder wurde bei eBay widerrufen. Einfach erneut **Mit eBay verbinden**.

**Ein Drucker erscheint nicht.** Prüfe, ob er Daten an denselben MQTT-Broker sendet, den Layra in der config.yml nutzt, und ob `baseTopic` bzw. `eufymake.topic` stimmen. Im Log steht, worauf Layra hört.

**Ein Druck hat 0 g Filament.** Es war keine Spule zugeordnet oder der Drucker meldet keinen Verbrauch. Ordne die Spule in der Druckliste nachträglich zu, oder trage den Druck manuell ein und lösche den leeren.

**Layra erkennt Druckzeit und Gramm in meiner Datei nicht.** Bei einem Projekt (.3mf) fehlen die Werte, wenn es vor dem Slicen gespeichert wurde. Slice es und speichere es noch einmal, oder exportiere den G-Code. Sonst trägst du die Werte unter **Kalkulation öffnen** von Hand ein.

**Ein Druck gehört zum falschen Auftrag.** Öffne den Auftrag, Schritt **Drucken**, und klick bei dem Druck auf **Lösen**. Willst du die Automatik gar nicht, schalte sie unter Einstellungen → Automatik ab.

**Ein fertiger Druck ist nicht im Inventar.** Layra bucht nur, wenn klar ist, welcher Artikel es ist. Prüf, ob der Dateiname mit dem Artikelnamen anfängt, ob beim Artikel **Stück je Druck** größer als 0 ist und ob unter **Zu tun** eine Frage dazu steht. Von Hand geht es unter **Drucke → Ins Inventar**. Ziehst du die Druckdatei einmal in den Artikel, erkennt Layra ihn künftig an ihrem Namen.

**Der Lagerbestand stimmt nicht.** Spule nachwiegen. Fehldrucke, die nie erfasst wurden, kannst du als manuellen Druck eintragen.

**Ich habe mich auf einer Rechnung vertan.** Rechnung stornieren, Auftrag korrigieren, neue Rechnung schreiben. Die stornierte Rechnung bleibt der Vollständigkeit halber in der Liste.

**Kann ich eine Rechnungsnummer selbst festlegen?** Nein, die fünf Ziffern am Ende vergibt Layra zufällig und nie doppelt. Das Präfix stellst du unter Firma & Rechnung ein.

**Die Testmail kommt nicht an.** Prüfe Server, Port und Verschlüsselung (587 mit STARTTLS oder 465 mit SSL/TLS) und ob die Absenderadresse zu deinem Postfach gehört. Die Fehlermeldung des Servers steht im Hinweis. Fehlgeschlagene Mails zu einem Auftrag siehst du dort unter **E-Mails**.

**Der Shop zeigt „Layra nicht erreichbar“ oder keine Farben.** Prüfe, ob der Token in der config.php des Shops ein gültiger (nicht widerrufener) API-Token mit Berechtigung Shop oder Admin ist und ob eine Spule der Farbe genug Rest hat.

**Kann ich statt PostgreSQL die eingebaute Datenbank nutzen?** Ja. Setz in `/etc/layra/config.yml` vor die Zeile `postgres:` ein `#` und starte Layra neu. Dann nutzt Layra die Datei unter `database`. Willst du deine Daten mitnehmen, mach vorher **Backup jetzt** und spiel das Backup danach wieder ein. Backups funktionieren mit beiden Datenbanken gleich.

**Ich habe mein Handy verloren.** Melde dich mit einem Ersatzcode an (auf der Anmeldeseite **Handy nicht da? Ersatzcode verwenden**), geh auf Einstellungen → Benutzer → **Anderes Handy** und richte die App neu ein. Melde das alte Handy in der Liste darunter ab. Hast du auch keine Ersatzcodes, hilft der Befehl `--reset-2fa` auf dem Server (siehe Anmeldung).

**„Von außerhalb deines Netzes geht die Anmeldung nur mit eingerichteter Zwei-Faktor-Anmeldung“, dabei bin ich zu Hause.** Du hast Layra über die Adresse aus dem Internet geöffnet oder dein Gerät nutzt eine öffentliche IPv6-Adresse. Öffne Layra über die Adresse im Heimnetz (`http://192.168.…:8090`) und richte die Zwei-Faktor-Anmeldung ein.

**Wie bekomme ich meine Daten auf einen neuen Server?** Auf dem alten Server **Backup jetzt** und herunterladen. Auf dem neuen Layra installieren, Admin-Konto anlegen, unter Einstellungen → Backups **Backup-Datei einspielen…** wählen. Danach meldest du dich mit deinem alten Passwort an.

**Mein Logo sieht im Ausdruck grau aus.** Lade es mit dem Haken „Schwarz-Weiß“ hoch, oder nimm eine Version mit klaren schwarzen Flächen.
