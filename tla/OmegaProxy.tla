----------------------------- MODULE OmegaProxy -----------------------------
(***************************************************************************)
(* Modell des Omega AI Proxy: Scheduler (proxy/src/scheduler.rs), Engines  *)
(* bzw. vLLM-Instanzen des Agenten (agent/src/vllm.rs), Abgleich           *)
(* (reconcile) und Pool.                                                   *)
(*                                                                         *)
(* Abgebildet sind:                                                        *)
(*   - acquire/plan: Platz reservieren, Verdrängte entladen, laden, Guard  *)
(*   - die abgekoppelten Lade- und Entlade-Tasks (tokio::spawn) samt der   *)
(*     Lade-Sperre je Rechner (load_locks)                                 *)
(*   - der Lebenszyklus einer Instanz beim Agenten: stopped, starting,     *)
(*     running, stopping, failed (Ollama und llama.cpp sind derselbe       *)
(*     Automat ohne den Agenten dazwischen)                                *)
(*   - reconcile_engine in zwei Schritten: Liste der geladenen Modelle     *)
(*     holen (await), später unter der Sperre anwenden                     *)
(*   - Rechner aus dem Pool nehmen, Auslaufen lassen (drain)               *)
(*   - Planung je Karte für vLLM-Instanzen mit eigenen Karten              *)
(*     (card_shortfall, pick_victims, die Prüfung vor dem Start)           *)
(*   - Abbruch durch den Client, max_wait_secs, Fehler der Engines         *)
(*                                                                         *)
(* Abstrahiert sind: Zeit (Mindestverweildauer und Fristen sind Aktionen,  *)
(* die irgendwann eintreten), der tatsächlich freie Speicher laut Agent    *)
(* (real_free_mb, hier nur das Budget), Kontingente, Zeitplan und das      *)
(* automatische Laden gepinnter Modelle (ein Pin ist hier nur: wird nicht  *)
(* verdrängt) und Modelle von Ollama und llama.cpp auf den Karten (sie     *)
(* haben hier keine eigenen Karten). Die Wahl des Rechners (choose_node)   *)
(* ist beliebig unter den Rechnern im Pool, die Wahl der Verdrängten       *)
(* beliebig unter den ausreichenden Mengen; beides ist großzügiger als der *)
(* Code.                                                                   *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Nodes,          \* Rechner (Zeichenketten)
    Models,         \* Modelle (Zeichenketten)
    Requests,       \* Anfragen (Zeichenketten)
    Capacity,       \* [Nodes -> Nat]: Budget je Rechner (budget_mb)
    Size,           \* [Models -> Nat]: Speicherbedarf (estimate_mb)
    Target,         \* [Requests -> Models]: Modell der Anfrage
    Super,          \* Anfragen mit Super-Key (override_pins)
    Pinned,         \* gepinnte Schlüssel <<Rechner, Modell>>
    Timeouts,       \* max_wait_secs kann ablaufen
    ClientAborts,   \* Clients brechen wartende Anfragen ab
    EngineFaults,   \* Start scheitert, Absturz, Entladen scheitert, Laden abgelehnt
    LoadTimeouts,   \* der Proxy gibt ein Laden auf, während die Instanz noch startet
    MaxPoolChanges, \* so oft wird ein Rechner aus dem Pool genommen oder zurückgegeben
    Reconcile,      \* der Abgleich läuft
    ReconcileFix,   \* vorgeschlagene Korrektur: veraltete Liste nicht anwenden
    Cards,          \* Grafikkarten eines Rechners (jeder Rechner hat dieselben)
    CardsOf,        \* [Models -> SUBSET Cards]: Karten einer vLLM-Instanz; {} ohne eigene
    CardCap,        \* [Cards -> Nat]: Speicher je Karte
    Share           \* [Models -> Nat]: Bedarf je Karte (memory_mb gleichmäßig verteilt)

Keys == Nodes \X Models
NodeOf(k) == k[1]
ModelOf(k) == k[2]

Free == "-frei-"
NoReq == "-keine-"

ASSUME /\ Free \notin Models
       /\ NoReq \notin Requests
       /\ Super \subseteq Requests
       /\ Pinned \subseteq Keys
       /\ MaxPoolChanges \in Nat
       /\ {Timeouts, ClientAborts, EngineFaults, LoadTimeouts, Reconcile, ReconcileFix}
              \subseteq BOOLEAN
       /\ \A m \in Models : CardsOf[m] \subseteq Cards

VARIABLES
    req,         \* Anfrage: new, waiting, awaiting, serving, done, failed, aborted
    node,        \* von locate gewählter Rechner der Anfrage
    slot,        \* Buchhaltung des Schedulers: absent, loading, loaded, unloading
    inFlight,    \* laufende Anfragen je Slot (Guards)
    mature,      \* Mindestverweildauer abgelaufen
    load,        \* Task für einen reservierten Slot: none, evict, lock, start
    owner,       \* Anfrage, die auf diesen Task wartet (acquire awaitet den JoinHandle)
    evictOk,     \* bisher sind alle Verdrängten des Tasks entladen
    unl,         \* wer einen Slot entlädt: none, evict (Task), drain (Pool)
    evFor,       \* bei unl = evict: für welchen Schlüssel verdrängt wird
    lock,        \* Lade-Sperre je Rechner: Free oder das Modell, das lädt
    engine,      \* tatsächlicher Zustand der Instanz: stopped, starting, running, stopping, failed
    out,         \* Rechner ist nicht im Pool
    poolChanges,
    reconOn,     \* ein Abgleich hat seine Liste geholt und noch nicht angewandt
    snap,        \* diese Liste: Modelle, die die Engine als geladen meldete
    dirty,       \* seit dem Holen der Liste hat sich die Buchhaltung des Rechners geändert
    misrouted    \* Anfragen, die einen Guard bekamen, obwohl die Instanz nicht lief

vars == <<req, node, slot, inFlight, mature, load, owner, evictOk, unl, evFor, lock,
          engine, out, poolChanges, reconOn, snap, dirty, misrouted>>

Terminal == {"done", "failed", "aborted"}

K(r) == <<node[r], Target[r]>>
OnNode(n) == {k \in Keys : NodeOf(k) = n}

RECURSIVE SumSize(_)
SumSize(S) == IF S = {} THEN 0
              ELSE LET k == CHOOSE x \in S : TRUE
                   IN Size[ModelOf(k)] + SumSize(S \ {k})

\* Summe aller Slots des Rechners, auch der ladenden und der, die gerade entladen werden
Used(n) == SumSize({k \in OnNode(n) : slot[k] # "absent"})

Touch(n) == dirty' = [dirty EXCEPT ![n] = TRUE]

\* Karten: Was eine Instanz auf ihren Karten belegt, sieht der Agent, solange sie startet,
\* läuft oder stoppt; eine reservierte, noch nicht gestartete zählt der Proxy dazu
\* (loading_on_cards). Modelle ohne eigene Karten (Ollama, llama.cpp) spielen hier keine Rolle.
Occupies(k) == engine[k] \in {"starting", "running", "stopping"} \/ slot[k] = "loading"

RECURSIVE SumShare(_)
SumShare(S) == IF S = {} THEN 0
               ELSE LET k == CHOOSE x \in S : TRUE
                    IN Share[ModelOf(k)] + SumShare(S \ {k})

OnCard(n, c) == {k \in OnNode(n) : c \in CardsOf[ModelOf(k)]}

\* Belegt auf Karte c des Rechners von k, ohne k selbst
CardUsed(k, c) == SumShare({x \in OnCard(NodeOf(k), c) \ {k} : Occupies(x)})

\* card_shortfall: Karten, auf denen der Teil von k nicht mehr passt, und wie viel dort fehlt
ShortCards(k) == {c \in CardsOf[ModelOf(k)] : CardUsed(k, c) + Share[ModelOf(k)] > CardCap[c]}
CardShort(k, c) == CardUsed(k, c) + Share[ModelOf(k)] - CardCap[c]

\* Was das Verdrängen von V auf Karte c frei macht
CardFreed(V, c) == SumShare({v \in V : c \in CardsOf[ModelOf(v)]})

\* Ergebnis eines Tasks an die wartende Anfrage; ist sie abgebrochen, erfährt es niemand
Wake(k, result) == IF owner[k] = NoReq THEN req ELSE [req EXCEPT ![owner[k]] = result]

Init ==
    /\ req = [r \in Requests |-> "new"]
    /\ node = [r \in Requests |-> CHOOSE n \in Nodes : TRUE]
    /\ slot = [k \in Keys |-> "absent"]
    /\ inFlight = [k \in Keys |-> 0]
    /\ mature = [k \in Keys |-> FALSE]
    /\ load = [k \in Keys |-> "none"]
    /\ owner = [k \in Keys |-> NoReq]
    /\ evictOk = [k \in Keys |-> TRUE]
    /\ unl = [k \in Keys |-> "none"]
    /\ evFor = [k \in Keys |-> k]
    /\ lock = [n \in Nodes |-> Free]
    /\ engine = [k \in Keys |-> "stopped"]
    /\ out = [n \in Nodes |-> FALSE]
    /\ poolChanges = 0
    /\ reconOn = [n \in Nodes |-> FALSE]
    /\ snap = [n \in Nodes |-> {}]
    /\ dirty = [n \in Nodes |-> FALSE]
    /\ misrouted = {}

-----------------------------------------------------------------------------
(* Anfragen: routes::handle, Scheduler::locate und Scheduler::acquire *)

\* locate: ein Rechner im Pool; gibt es keinen, 503 (SchedError::OutOfPool)
Arrive(r) ==
    /\ req[r] = "new"
    /\ \/ \E n \in Nodes :
            /\ ~out[n]
            /\ node' = [node EXCEPT ![r] = n]
            /\ req' = [req EXCEPT ![r] = "waiting"]
       \/ /\ \A n \in Nodes : out[n]
          /\ req' = [req EXCEPT ![r] = "failed"]
          /\ UNCHANGED node
    /\ UNCHANGED <<slot, inFlight, mature, load, owner, evictOk, unl, evFor, lock, engine,
                   out, poolChanges, reconOn, snap, dirty, misrouted>>

\* acquire: Slot ist Loaded, in_flight += 1, Guard
Acquire(r) ==
    LET k == K(r) IN
    /\ req[r] = "waiting"
    /\ ~out[node[r]]
    /\ slot[k] = "loaded"
    /\ req' = [req EXCEPT ![r] = "serving"]
    /\ inFlight' = [inFlight EXCEPT ![k] = @ + 1]
    /\ misrouted' = IF engine[k] = "running" THEN misrouted ELSE misrouted \cup {r}
    /\ UNCHANGED <<node, slot, mature, load, owner, evictOk, unl, evFor, lock, engine,
                   out, poolChanges, reconOn, snap, dirty>>

\* Modelle, die plan() verdrängen darf
Candidates(n, super) ==
    {v \in OnNode(n) : /\ slot[v] = "loaded"
                       /\ inFlight[v] = 0
                       /\ mature[v]
                       /\ (super \/ v \notin Pinned)}

\* acquire -> plan: Platz reservieren und einen Task starten, der lädt oder erst verdrängt.
\* missing_mb: auf einem leeren Rechner wird auch ein zu großes Modell versucht; ist der Rechner
\* belegt, muss dafür alles weichen.
Plan(r) ==
    LET k == K(r)
        n == node[r]
        need == Size[Target[r]]
        used == Used(n)
        missing == IF used = 0 \/ used + need <= Capacity[n] THEN 0
                   ELSE IF need > Capacity[n] THEN used
                   ELSE used + need - Capacity[n]
        short == ShortCards(k)
        \* pick_victims: genug für das Budget und für jede knappe Karte
        Enough(V) == /\ SumSize(V) >= missing
                     /\ \A c \in short : CardFreed(V, c) >= CardShort(k, c)
    IN
    /\ req[r] = "waiting"
    /\ ~out[n]
    /\ slot[k] = "absent"
    /\ IF missing = 0 /\ short = {}
       THEN /\ slot' = [slot EXCEPT ![k] = "loading"]
            /\ load' = [load EXCEPT ![k] = "lock"]
            /\ UNCHANGED <<unl, evFor, evictOk>>
       ELSE \E V \in SUBSET Candidates(n, r \in Super) :
            /\ V # {}
            /\ Enough(V)
            \* pick_victims hört auf, sobald genug frei wird
            /\ \E v \in V : ~Enough(V \ {v})
            \* Super-Keys verdrängen Gepinntes erst, wenn Ungepinntes nicht reicht
            /\ Enough(Candidates(n, FALSE)) => (V \cap Pinned = {})
            /\ slot' = [x \in Keys |-> IF x = k THEN "loading"
                                       ELSE IF x \in V THEN "unloading" ELSE slot[x]]
            /\ load' = [load EXCEPT ![k] = "evict"]
            /\ unl' = [x \in Keys |-> IF x \in V THEN "evict" ELSE unl[x]]
            /\ evFor' = [x \in Keys |-> IF x \in V THEN k ELSE evFor[x]]
            /\ evictOk' = [evictOk EXCEPT ![k] = TRUE]
    /\ owner' = [owner EXCEPT ![k] = r]
    /\ req' = [req EXCEPT ![r] = "awaiting"]
    /\ Touch(n)
    /\ UNCHANGED <<node, inFlight, mature, lock, engine, out, poolChanges, reconOn, snap,
                   misrouted>>

\* Die Antwort ist durch (oder der Client bricht den Strom ab): Guard::drop
Complete(r) ==
    LET k == K(r) IN
    /\ req[r] = "serving"
    /\ req' = [req EXCEPT ![r] = "done"]
    /\ inFlight' = [inFlight EXCEPT ![k] = IF @ > 0 THEN @ - 1 ELSE 0]
    /\ UNCHANGED <<node, slot, mature, load, owner, evictOk, unl, evFor, lock, engine,
                   out, poolChanges, reconOn, snap, dirty, misrouted>>

\* max_wait_secs: nur in der Warteschleife; auf den eigenen Task wartet acquire ohne Frist
Timeout(r) ==
    /\ Timeouts
    /\ req[r] = "waiting"
    /\ req' = [req EXCEPT ![r] = "failed"]
    /\ UNCHANGED <<node, slot, inFlight, mature, load, owner, evictOk, unl, evFor, lock,
                   engine, out, poolChanges, reconOn, snap, dirty, misrouted>>

\* Der Client gibt auf; ein laufender Task arbeitet weiter (tokio::spawn)
Abort(r) ==
    /\ ClientAborts
    /\ req[r] \in {"waiting", "awaiting"}
    /\ req' = [req EXCEPT ![r] = "aborted"]
    /\ owner' = IF req[r] = "awaiting" THEN [owner EXCEPT ![K(r)] = NoReq] ELSE owner
    /\ UNCHANGED <<node, slot, inFlight, mature, load, evictOk, unl, evFor, lock, engine,
                   out, poolChanges, reconOn, snap, dirty, misrouted>>

\* acquire: der Rechner ist inzwischen nicht mehr im Pool
FailOutOfPool(r) ==
    /\ req[r] = "waiting"
    /\ out[node[r]]
    /\ req' = [req EXCEPT ![r] = "failed"]
    /\ UNCHANGED <<node, slot, inFlight, mature, load, owner, evictOk, unl, evFor, lock,
                   engine, out, poolChanges, reconOn, snap, dirty, misrouted>>

-----------------------------------------------------------------------------
(* Entladen: Scheduler::unload_model, engines::unload, Manager::stop *)

\* Stoppbefehl an die Engine bzw. den Agenten
StopEngine(v) ==
    /\ slot[v] = "unloading"
    /\ engine[v] \in {"running", "starting"}
    /\ engine' = [engine EXCEPT ![v] = "stopping"]
    /\ UNCHANGED <<req, node, slot, inFlight, mature, load, owner, evictOk, unl, evFor,
                   lock, out, poolChanges, reconOn, snap, dirty, misrouted>>

\* Die Engine meldet das Modell nicht mehr: Slot weg
UnloadDone(v) ==
    /\ slot[v] = "unloading"
    /\ engine[v] \in {"stopped", "failed"}
    /\ slot' = [slot EXCEPT ![v] = "absent"]
    /\ unl' = [unl EXCEPT ![v] = "none"]
    /\ Touch(NodeOf(v))
    /\ UNCHANGED <<req, node, inFlight, mature, load, owner, evictOk, evFor, lock, engine,
                   out, poolChanges, reconOn, snap, misrouted>>

\* Entladen gescheitert (Fehler oder Zeitlimit): der Slot gilt wieder als geladen, gleich in
\* welchem Zustand die Instanz tatsächlich ist
UnloadFails(v) ==
    /\ EngineFaults
    /\ slot[v] = "unloading"
    /\ slot' = [slot EXCEPT ![v] = "loaded"]
    /\ evictOk' = IF unl[v] = "evict" THEN [evictOk EXCEPT ![evFor[v]] = FALSE] ELSE evictOk
    /\ unl' = [unl EXCEPT ![v] = "none"]
    /\ Touch(NodeOf(v))
    /\ UNCHANGED <<req, node, inFlight, mature, load, owner, evFor, lock, engine, out,
                   poolChanges, reconOn, snap, misrouted>>

\* Alle Verdrängten sind durch: laden, oder die Reservierung aufgeben und neu planen
EvictFinished(k) ==
    /\ load[k] = "evict"
    /\ \A v \in Keys : ~(unl[v] = "evict" /\ evFor[v] = k)
    /\ IF evictOk[k]
       THEN /\ load' = [load EXCEPT ![k] = "lock"]
            /\ UNCHANGED <<slot, owner, req, dirty>>
       ELSE /\ slot' = [slot EXCEPT ![k] = "absent"]
            /\ load' = [load EXCEPT ![k] = "none"]
            /\ req' = Wake(k, "waiting")
            /\ owner' = [owner EXCEPT ![k] = NoReq]
            /\ Touch(NodeOf(k))
    /\ UNCHANGED <<node, inFlight, mature, evictOk, unl, evFor, lock, engine, out,
                   poolChanges, reconOn, snap, misrouted>>

-----------------------------------------------------------------------------
(* Laden: Scheduler::load_model, engines::load, Manager::start *)

\* Lade-Sperre des Rechners nehmen und die Instanz starten. Läuft oder startet sie schon,
\* ändert der Start nichts; wird sie gerade gestoppt, antwortet der Agent mit 409. Vorher
\* prüft der Proxy beim Agenten, ob der Teil auf jeder Karte passt.
TakeLock(k) ==
    /\ load[k] = "lock"
    /\ lock[NodeOf(k)] = Free
    /\ ShortCards(k) = {}
    /\ lock' = [lock EXCEPT ![NodeOf(k)] = ModelOf(k)]
    /\ load' = [load EXCEPT ![k] = "start"]
    /\ engine' = [engine EXCEPT ![k] = IF @ \in {"stopped", "failed"} THEN "starting" ELSE @]
    /\ UNCHANGED <<req, node, slot, inFlight, mature, owner, evictOk, unl, evFor, out,
                   poolChanges, reconOn, snap, dirty, misrouted>>

\* Die Instanz ist bereit: Slot Loaded, wartende Anfragen dürfen
LoadOk(k) ==
    /\ load[k] = "start"
    /\ engine[k] = "running"
    /\ slot' = [slot EXCEPT ![k] = "loaded"]
    /\ mature' = [mature EXCEPT ![k] = FALSE]
    /\ load' = [load EXCEPT ![k] = "none"]
    /\ lock' = [lock EXCEPT ![NodeOf(k)] = Free]
    /\ req' = Wake(k, "waiting")
    /\ owner' = [owner EXCEPT ![k] = NoReq]
    /\ Touch(NodeOf(k))
    /\ UNCHANGED <<node, inFlight, evictOk, unl, evFor, engine, out, poolChanges, reconOn,
                   snap, misrouted>>

\* Laden gescheitert: Slot weg, die auslösende Anfrage bekommt LoadFailed (502). Mit
\* LoadTimeouts gibt der Proxy auch auf, während die Instanz beim Agenten noch startet.
LoadFail(k) ==
    /\ load[k] = "start"
    /\ \/ engine[k] \in {"failed", "stopped", "stopping"}
       \/ LoadTimeouts /\ engine[k] = "starting"
    /\ slot' = [slot EXCEPT ![k] = "absent"]
    /\ load' = [load EXCEPT ![k] = "none"]
    /\ lock' = [lock EXCEPT ![NodeOf(k)] = Free]
    /\ req' = Wake(k, "failed")
    /\ owner' = [owner EXCEPT ![k] = NoReq]
    /\ Touch(NodeOf(k))
    /\ UNCHANGED <<node, inFlight, mature, evictOk, unl, evFor, engine, out, poolChanges,
                   reconOn, snap, misrouted>>

\* Die letzte Prüfung vor dem Laden lehnt ab: zu wenig freier Speicher laut Agent (das ist hier
\* nur ein Fehler der Engines) oder auf einer Karte der Instanz
LoadRefused(k) ==
    /\ EngineFaults \/ ShortCards(k) # {}
    /\ load[k] = "lock"
    /\ lock[NodeOf(k)] = Free
    /\ slot' = [slot EXCEPT ![k] = "absent"]
    /\ load' = [load EXCEPT ![k] = "none"]
    /\ req' = Wake(k, "failed")
    /\ owner' = [owner EXCEPT ![k] = NoReq]
    /\ Touch(NodeOf(k))
    /\ UNCHANGED <<node, inFlight, mature, evictOk, unl, evFor, lock, engine, out,
                   poolChanges, reconOn, snap, misrouted>>

-----------------------------------------------------------------------------
(* Engine bzw. Instanz beim Agenten: Manager::monitor *)

EngineStep(k, from, to) ==
    /\ engine[k] = from
    /\ engine' = [engine EXCEPT ![k] = to]
    /\ UNCHANGED <<req, node, slot, inFlight, mature, load, owner, evictOk, unl, evFor,
                   lock, out, poolChanges, reconOn, snap, dirty, misrouted>>

EngineReady(k) == EngineStep(k, "starting", "running")
EngineStopped(k) == EngineStep(k, "stopping", "stopped")
\* Start scheitert oder überschreitet startup_timeout_secs
EngineStartFails(k) == EngineFaults /\ EngineStep(k, "starting", "failed")
\* Absturz, oder die Engine entlädt von sich aus
EngineCrash(k) == EngineFaults /\ EngineStep(k, "running", "failed")

\* min_resident_secs ist abgelaufen
Mature(k) ==
    /\ slot[k] = "loaded"
    /\ ~mature[k]
    /\ mature' = [mature EXCEPT ![k] = TRUE]
    /\ UNCHANGED <<req, node, slot, inFlight, load, owner, evictOk, unl, evFor, lock,
                   engine, out, poolChanges, reconOn, snap, dirty, misrouted>>

-----------------------------------------------------------------------------
(* Abgleich: Scheduler::reconcile_engine *)

\* engines::list_loaded: laufende, startende und stoppende Instanzen gelten als geladen
ReconSnapshot(n) ==
    /\ Reconcile
    /\ ~reconOn[n]
    /\ reconOn' = [reconOn EXCEPT ![n] = TRUE]
    /\ snap' = [snap EXCEPT ![n] =
                   {ModelOf(k) : k \in {x \in OnNode(n) :
                        engine[x] \in {"running", "starting", "stopping"}}}]
    /\ dirty' = [dirty EXCEPT ![n] = FALSE]
    /\ UNCHANGED <<req, node, slot, inFlight, mature, load, owner, evictOk, unl, evFor,
                   lock, engine, out, poolChanges, misrouted>>

\* Später, unter der Sperre: ungenutzte Loaded-Slots, die die Liste nicht nennt, fallen weg;
\* genannte Modelle ohne Slot werden als Loaded übernommen ("ist bereits geladen").
\* Mit ReconcileFix wird eine Liste verworfen, wenn sich die Buchhaltung seither geändert hat.
ReconApply(n) ==
    /\ reconOn[n]
    /\ reconOn' = [reconOn EXCEPT ![n] = FALSE]
    /\ IF ReconcileFix /\ dirty[n]
       THEN UNCHANGED <<slot, mature>>
       ELSE LET new == [k \in Keys |->
                          IF NodeOf(k) # n THEN slot[k]
                          ELSE IF slot[k] = "loaded" /\ inFlight[k] = 0
                                  /\ ModelOf(k) \notin snap[n] THEN "absent"
                          ELSE IF slot[k] = "absent" /\ ModelOf(k) \in snap[n] THEN "loaded"
                          ELSE slot[k]]
            IN /\ slot' = new
               /\ mature' = [k \in Keys |-> IF slot[k] = "absent" /\ new[k] = "loaded"
                                            THEN FALSE ELSE mature[k]]
    /\ UNCHANGED <<req, node, inFlight, load, owner, evictOk, unl, evFor, lock, engine,
                   out, poolChanges, snap, dirty, misrouted>>

-----------------------------------------------------------------------------
(* Pool: Scheduler::apply_schedule *)

TogglePool(n) ==
    /\ poolChanges < MaxPoolChanges
    /\ out' = [out EXCEPT ![n] = ~@]
    /\ poolChanges' = poolChanges + 1
    /\ UNCHANGED <<req, node, slot, inFlight, mature, load, owner, evictOk, unl, evFor,
                   lock, engine, reconOn, snap, dirty, misrouted>>

\* Ungenutzte Modelle auf einem Rechner außerhalb des Pools entladen
DrainStart(k) ==
    /\ out[NodeOf(k)]
    /\ slot[k] = "loaded"
    /\ inFlight[k] = 0
    /\ slot' = [slot EXCEPT ![k] = "unloading"]
    /\ unl' = [unl EXCEPT ![k] = "drain"]
    /\ Touch(NodeOf(k))
    /\ UNCHANGED <<req, node, inFlight, mature, load, owner, evictOk, evFor, lock, engine,
                   out, poolChanges, reconOn, snap, misrouted>>

-----------------------------------------------------------------------------

\* Alle Anfragen sind beantwortet; ohne diesen Schritt meldete TLC das Ende als Deadlock
Finished ==
    /\ \A r \in Requests : req[r] \in Terminal
    /\ UNCHANGED vars

Next ==
    \/ \E r \in Requests :
          Arrive(r) \/ Acquire(r) \/ Plan(r) \/ Complete(r) \/ Timeout(r) \/ Abort(r)
          \/ FailOutOfPool(r)
    \/ \E k \in Keys :
          StopEngine(k) \/ UnloadDone(k) \/ UnloadFails(k) \/ EvictFinished(k)
          \/ TakeLock(k) \/ LoadOk(k) \/ LoadFail(k) \/ LoadRefused(k)
          \/ EngineReady(k) \/ EngineStopped(k) \/ EngineStartFails(k) \/ EngineCrash(k)
          \/ Mature(k) \/ DrainStart(k)
    \/ \E n \in Nodes : ReconSnapshot(n) \/ ReconApply(n) \/ TogglePool(n)
    \/ Finished

\* Was der Code und die Engines von sich aus irgendwann tun. Stark fair sind die Schritte, die
\* ein anderer immer wieder kurz unmöglich machen kann (Slot verdrängt, Sperre vergeben). Die
\* Frist ist stark fair, weil acquire sie nach jeder Runde prüft, auch nach einem eigenen Task:
\* Scheitert das Verdrängen immer wieder, endet die Anfrage trotzdem nach max_wait_secs.
Fairness ==
    /\ \A r \in Requests :
          /\ WF_vars(Arrive(r))
          /\ SF_vars(Acquire(r))
          /\ SF_vars(Plan(r))
          /\ WF_vars(Complete(r))
          \* nur mit Fristen: ohne kostet die starke Fairness TLC viel Zeit für nichts
          /\ Timeouts => SF_vars(Timeout(r))
          /\ WF_vars(FailOutOfPool(r))
    /\ \A k \in Keys :
          /\ WF_vars(StopEngine(k))
          /\ WF_vars(UnloadDone(k))
          /\ WF_vars(EvictFinished(k))
          /\ SF_vars(TakeLock(k))
          /\ WF_vars(LoadOk(k))
          /\ WF_vars(LoadFail(k))
          /\ WF_vars(EngineReady(k))
          /\ WF_vars(EngineStopped(k))
          /\ WF_vars(Mature(k))
          /\ WF_vars(DrainStart(k))
    /\ \A n \in Nodes : WF_vars(ReconApply(n))

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
(* Invarianten *)

TypeOK ==
    /\ req \in [Requests -> {"new", "waiting", "awaiting", "serving"} \cup Terminal]
    /\ node \in [Requests -> Nodes]
    /\ slot \in [Keys -> {"absent", "loading", "loaded", "unloading"}]
    /\ inFlight \in [Keys -> 0..Cardinality(Requests)]
    /\ mature \in [Keys -> BOOLEAN]
    /\ load \in [Keys -> {"none", "evict", "lock", "start"}]
    /\ owner \in [Keys -> Requests \cup {NoReq}]
    /\ evictOk \in [Keys -> BOOLEAN]
    /\ unl \in [Keys -> {"none", "evict", "drain"}]
    /\ evFor \in [Keys -> Keys]
    /\ lock \in [Nodes -> Models \cup {Free}]
    /\ engine \in [Keys -> {"stopped", "starting", "running", "stopping", "failed"}]
    /\ out \in [Nodes -> BOOLEAN]
    /\ poolChanges \in 0..MaxPoolChanges
    /\ reconOn \in [Nodes -> BOOLEAN]
    /\ snap \in [Nodes -> SUBSET Models]
    /\ dirty \in [Nodes -> BOOLEAN]
    /\ misrouted \subseteq Requests

\* in_flight zählt genau die Anfragen mit Guard
GuardsCounted ==
    \A k \in Keys :
        inFlight[k] = Cardinality({r \in Requests : req[r] = "serving" /\ K(r) = k})

\* Solange eine Anfrage läuft, bleibt ihr Slot Loaded: nie entladen während laufender Anfragen
ServingKeepsSlot ==
    \A r \in Requests : req[r] = "serving" => slot[K(r)] = "loaded"

\* Jeder reservierte Slot hat seinen Task und umgekehrt; kein Slot bleibt für immer in
\* Loading oder Unloading hängen, weil niemand mehr an ihm arbeitet
TasksMatchSlots ==
    \A k \in Keys :
        /\ (load[k] # "none") <=> (slot[k] = "loading")
        /\ (unl[k] # "none") <=> (slot[k] = "unloading")

\* Die Lade-Sperre hält genau der Task, der gerade lädt
LockHeldByLoader ==
    /\ \A n \in Nodes : lock[n] # Free => load[<<n, lock[n]>>] = "start"
    /\ \A k \in Keys : load[k] = "start" => lock[NodeOf(k)] = ModelOf(k)

\* Keine verlorene Anfrage: wer auf einen Task wartet, den weckt dieser Task auch
AwaitingHasTask ==
    \A r \in Requests :
        req[r] = "awaiting" => /\ owner[K(r)] = r
                               /\ load[K(r)] # "none"

\* Die Buchhaltung überbucht keinen Rechner: was lädt oder geladen ist, passt ins Budget.
\* Slots, die gerade für eine Reservierung entladen werden, zählen hier nicht (in Used schon,
\* deshalb liegt Used während einer Verdrängung über dem Budget). Einzige Ausnahme ist das
\* eine zu große Modell auf einem sonst leeren Rechner. Gilt nur ohne EngineFaults: ein
\* gescheitertes Entladen macht den Slot wieder Loaded, bevor die Reservierung fällt.
WithinBudget ==
    \A n \in Nodes :
        \/ SumSize({k \in OnNode(n) : slot[k] \in {"loading", "loaded"}}) <= Capacity[n]
        \* Ein zu großes Modell allein; was dafür noch entlädt, zählt wie oben nicht mit
        \/ Cardinality({k \in OnNode(n) : slot[k] \in {"loading", "loaded"}}) = 1

\* Keine Karte ist überbelegt: Was dort startet, läuft oder stoppt, passt in ihren Speicher.
\* Gilt nur ohne EngineFaults (ein gescheitertes Entladen lässt die Instanz weiterlaufen).
WithinCards ==
    \A n \in Nodes, c \in Cards :
        SumShare({k \in OnCard(n, c) : engine[k] \in {"starting", "running", "stopping"}})
            <= CardCap[c]

\* Keine Anfrage wird an eine Instanz durchgereicht, die nicht läuft. Gilt nur ohne Fehler der
\* Engines (EngineFaults, LoadTimeouts): nach einem Absturz ist das bis zum nächsten Abgleich
\* unvermeidbar.
NoMisroute == misrouted = {}

-----------------------------------------------------------------------------
(* Lebendigkeit *)

\* Keine Anfrage geht verloren: jede bekommt eine Antwort (Erfolg, Fehler oder Abbruch)
EveryRequestAnswered ==
    \A r \in Requests : (req[r] # "new") ~> (req[r] \in Terminal)

\* Ohne Fehler, Fristen und Abbrüche wird jede Anfrage auch bedient
EveryRequestServed ==
    \A r \in Requests : <>(req[r] = "done")

=============================================================================
