--------------------------------- MODULE MC ---------------------------------
(* Konkrete Größen für den Model Checker; die .cfg-Dateien wählen daraus. *)
EXTENDS OmegaProxy, TLC

\* Ein Rechner mit Platz für zwei Einheiten; A und B passen zusammen, C nur allein
OneNode == {"spark1"}
TwoNodes == {"spark1", "spark2"}
ThreeModels == {"A", "B", "C"}
TwoModels == {"A", "C"}

Cap2 == [n \in TwoNodes |-> 2]
Sizes == [m \in ThreeModels |-> IF m = "C" THEN 2 ELSE 1]
\* C ist größer als der Rechner: es lädt nur allein (missing_mb), A und B müssen weichen
SizesBig == [m \in ThreeModels |-> IF m = "C" THEN 3 ELSE 1]

Three == {"r1", "r2", "r3"}
\* Zwei Anfragen (an A und an C), damit die Prüfung der Lebendigkeit bei Pool.cfg kurz bleibt
TwoRequests == {"r1", "r3"}
Four == {"r1", "r2", "r3", "r4"}

\* Drei Anfragen an drei Modelle: jede Verdrängung kommt vor
TargetABC == ("r1" :> "A") @@ ("r2" :> "B") @@ ("r3" :> "C")
\* Zwei Anfragen an dasselbe Modell und zwei an eines, das nur allein passt
TargetAACC == ("r1" :> "A") @@ ("r2" :> "A") @@ ("r3" :> "C") @@ ("r4" :> "C")
\* Zwei Rechner, zwei Modelle
TargetAAC == ("r1" :> "A") @@ ("r2" :> "A") @@ ("r3" :> "C")

NoRequests == {}
NoKeys == {}
\* A ist gepinnt, r3 kommt mit einem Super-Key
PinA == {<<"spark1", "A">>}
SuperR3 == {"r3"}

\* Ohne eigene Karten: alle Läufe außer Cards.cfg
NoCards == {}
NoCardsOf == [m \in ThreeModels |-> {}]
NoCardCap == [c \in NoCards |-> 0]
ZeroShare == [m \in ThreeModels |-> 0]

\* Zwei Karten mit Platz für je eine Einheit: A liegt auf g0, B auf g1, C braucht beide. Das
\* Budget des Rechners reicht für alles, es zählen nur die Karten.
TwoCards == {"g0", "g1"}
CardsABC == ("A" :> {"g0"}) @@ ("B" :> {"g1"}) @@ ("C" :> {"g0", "g1"})
OneEach == [c \in TwoCards |-> 1]
ShareOne == [m \in ThreeModels |-> 1]
Cap4 == [n \in TwoNodes |-> 4]
=============================================================================
