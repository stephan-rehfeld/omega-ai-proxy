# TLA+-Modell des Proxys

`OmegaProxy.tla` beschreibt Scheduler, Lade- und Entlade-Tasks, die Instanzen beim Agenten, den
Abgleich, den Pool und die Planung je Karte für vLLM-Instanzen mit eigenen Karten. Was abgebildet und was abstrahiert ist, steht im Kopf der Datei. `MC.tla`
enthält die konkreten Größen, die `.cfg`-Dateien wählen daraus.

**Stand (Dezember 2026): Alle Konfigurationen sind mit TLC 1.8.0 durchgelaufen.** Die Spalten
unten sind gemessen, auf einem Mac mit Apple Silicon (`-workers auto`).

## Laufen lassen

```sh
cd tla
curl -LO https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar
java -cp tla2tools.jar tlc2.TLC -workers auto -config Liveness.cfg MC.tla
```

TLC prüft dabei immer auch auf Deadlocks: einen Zustand, in dem noch Anfragen offen sind und
nichts mehr geschehen kann.

## Konfigurationen

| Datei | Was läuft | Ergebnis | Zustände | Dauer |
|---|---|---|---|---|
| `Liveness.cfg` | ein Rechner, drei Modelle (A und B passen zusammen, C nur allein), drei Anfragen; keine Fehler, keine Fristen, kein Abgleich | alles gilt, auch `EveryRequestServed` | 2.570 | 3 s |
| `Oversize.cfg` | wie `Liveness.cfg`, aber C ist größer als der Rechner und lädt nur, wenn A und B weichen | alles gilt, auch `EveryRequestServed` (vorher Deadlock: C wartete, solange etwas geladen war) | 2.570 | 3 s |
| `Contention.cfg` | je zwei Anfragen an zwei Modelle, die sich gegenseitig verdrängen | alles gilt | 2.432 | 7 s |
| `TwoSparks.cfg` | zwei Rechner | alles gilt | 7.211 | 29 s |
| `Cards.cfg` | zwei Karten mit Platz für je ein Modell; A liegt auf der ersten, B auf der zweiten, C braucht beide | alles gilt, auch `WithinCards` und `EveryRequestServed` | 2.714 | 4 s |
| `ReconcileRace.cfg` | wie `Liveness.cfg`, dazu der Abgleich wie im Code | **Verletzung** von `WithinBudget` (Befund B1, behoben, siehe `ReconcileFix.cfg`) | – | 1 s |
| `ReconcileFix.cfg` | Abgleich mit der Korrektur, die der Code inzwischen hat | alles gilt | 26.616 | 3 min |
| `Pool.cfg` | zwei Rechner, zweimal Pool-Wechsel, Fristen, zwei Anfragen | alles gilt | 12.577 | 39 s |
| `Pins.cfg` | A gepinnt, eine Anfrage mit Super-Key, Fristen | alles gilt | 6.096 | 53 s |
| `Faults.cfg` | Fehler der Engines, aufgegebenes Laden, Abbrüche, Fristen, Abgleich, zwei Anfragen | Buchhaltung bleibt konsistent, jede Anfrage bekommt eine Antwort | 244.570 | 12 min |

Gegenprobe für `Cards.cfg`: Ohne die Prüfung der Karten in `Plan` und vor dem Start meldet TLC
sofort eine Verletzung von `WithinCards`.

Dauert ein Lauf zu lange, in der `.cfg` weniger Anfragen oder Modelle wählen (`MC.tla`). Die
Prüfung der Lebendigkeit ist der teure Teil; ohne den Abschnitt `PROPERTIES` prüft TLC nur
Invarianten und Deadlocks.

## Was die Eigenschaften bedeuten

- `GuardsCounted`, `ServingKeepsSlot`: `in_flight` zählt genau die laufenden Anfragen, und
  solange eine läuft, wird ihr Modell nicht entladen.
- `TasksMatchSlots`, `LockHeldByLoader`: kein Slot bleibt in Loading oder Unloading liegen, ohne
  dass ein Task an ihm arbeitet; die Lade-Sperre hält genau der ladende Task.
- `AwaitingHasTask`: Eine Anfrage, die auf ihren Lade-Task wartet, wird von ihm auch geweckt.
- `WithinBudget`: Was lädt oder geladen ist, passt ins Budget des Rechners.
- `WithinCards`: Was auf einer Karte startet, läuft oder stoppt, passt in ihren Speicher.
- `NoMisroute`: Keine Anfrage geht an eine Instanz, die nicht läuft.
- `EveryRequestAnswered`: Jede Anfrage bekommt eine Antwort. In den Läufen ohne Fristen heißt
  das: Der Scheduler kommt ohne `max_wait_secs` aus und verhungert niemanden.
- `EveryRequestServed`: Ohne Fehler wird jede Anfrage auch bedient.

## Grenzen

- Zeit gibt es nicht. Dass ein Laden länger dauert als `max_wait_secs` (Befund B4), sieht das
  Modell nicht.
- Fairness ist angenommen: Engines antworten irgendwann, und eine Anfrage, deren Modell immer
  wieder geladen ist, nimmt es irgendwann auch (im Code sorgt dafür die Mindestverweildauer).
  Die Frist ist stark fair, weil `acquire` sie nach jeder Runde prüft; nur mit schwacher
  Fairness fand TLC in `Faults.cfg` eine Anfrage, deren Verdrängen ewig wieder scheitert.
- Die Lebendigkeit ist der teure Teil: Mit drei Anfragen dauerten `Pool.cfg` und `Faults.cfg`
  über 20 Minuten, deshalb laufen sie mit zweien.
- Der freie Speicher laut Agent, Kontingente, der Zeitplan und das automatische Laden gepinnter
  Modelle fehlen. Auf den Karten gibt es nur vLLM-Instanzen; Modelle von Ollama und llama.cpp,
  deren Lage der Proxy nicht kennt, kommen dort nicht vor.
