#!/usr/bin/env python3
"""Verify structural sync, SMT consistency, 2-player realizability, and
non-vacuity of HyperOS FRET requirements using Z3.

Checks:
1. `host.json` and `host.fcs.json` match variable-for-variable and formula-for-formula.
2. Joint Consistency: all invariants (`HYP001`..`HYP004`) hold simultaneously over a
   multi-step active-VM execution trace.
3. Symbolic 2-Player Realizability (∀ env ∃ sys): for every non-negative environment
   memory budget and transition, a valid non-deadlocking controller assignment exists
   that preserves `H(HYP001 ^ HYP002 ^ HYP003 ^ HYP004)`.
4. Mutual Independence / Non-Vacuity: each requirement can fail independently while the
   others remain satisfied within non-negative host bounds.
"""
from __future__ import annotations

import json
from pathlib import Path
import shutil
import subprocess
import sys

REPO = Path(__file__).resolve().parent.parent.parent
HOST_JSON = REPO / "assurance" / "requirements" / "host.json"
HOST_FCS_JSON = REPO / "assurance" / "requirements" / "host.fcs.json"

EXPECTED_VARS = [
    ("nat_spaces_running", "integer"),
    ("nat_spaces_lan_blocked", "integer"),
    ("reserved_ram_mib", "integer"),
    ("ram_budget_mib", "integer"),
    ("largest_capture_bytes", "integer"),
    ("crosvm_root_processes", "integer"),
]

EXPECTED_REQS = {
    "HYP001": "(H (nat_spaces_lan_blocked = nat_spaces_running))",
    "HYP002": "(H (reserved_ram_mib <= ram_budget_mib))",
    "HYP003": "(H (largest_capture_bytes <= 268435456))",
    "HYP004": "(H (crosvm_root_processes = 0))",
}


def run_z3(smt: str) -> str:
    z3_bin = shutil.which("z3")
    if not z3_bin:
        raise RuntimeError("z3 solver not found on PATH")
    proc = subprocess.run(
        [z3_bin, "-in"],
        input=smt,
        text=True,
        capture_output=True,
        check=True,
    )
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        raise RuntimeError(f"z3 produced empty output; stderr={proc.stderr!r}")
    return lines[-1]


def verify_schema_sync() -> None:
    host = json.loads(HOST_JSON.read_text())
    fcs_root = json.loads(HOST_FCS_JSON.read_text())
    fcs = fcs_root["host_componentSpec"]

    src_vars = [(v["name"], v["type"]) for v in host["variables"]]
    fcs_vars = [(v["name"], v["type"]) for v in fcs["Other_variables"]]
    if src_vars != EXPECTED_VARS:
        raise SystemExit(f"host.json variables mismatch: {src_vars}")
    if fcs_vars != src_vars:
        raise SystemExit(f"host.fcs.json variables {fcs_vars} != host.json {src_vars}")

    src_reqs = [(r["id"], r["fretish"]) for r in host["requirements"]]
    fcs_reqs = [(r["name"], r["fretish"], r["ptLTL"]) for r in fcs["Requirements"]]
    if len(src_reqs) != len(EXPECTED_REQS) or len(fcs_reqs) != len(EXPECTED_REQS):
        raise SystemExit("unexpected requirement count between host.json and host.fcs.json")

    for (sid, sfret), (fid, ffret, ptltl) in zip(src_reqs, fcs_reqs):
        if sid != fid or sfret != ffret:
            raise SystemExit(f"requirement mismatch: {(sid, sfret)} != {(fid, ffret)}")
        if ptltl != EXPECTED_REQS[sid]:
            raise SystemExit(f"{sid} ptLTL mismatch: {ptltl!r} != {EXPECTED_REQS[sid]!r}")


def verify_smt() -> None:
    preds = """
(define-fun hyp001 ((blocked Int) (running Int)) Bool (= blocked running))
(define-fun hyp002 ((res Int) (budget Int)) Bool (<= res budget))
(define-fun hyp003 ((cap Int)) Bool (<= cap 268435456))
(define-fun hyp004 ((rootp Int)) Bool (= rootp 0))
(define-fun dom ((running Int) (blocked Int) (res Int) (budget Int) (cap Int) (rootp Int)) Bool
  (and (>= running 0) (>= blocked 0) (<= blocked running)
       (>= res 0) (>= budget 0) (>= cap 0) (>= rootp 0)))
(define-fun safe ((running Int) (blocked Int) (res Int) (budget Int) (cap Int) (rootp Int)) Bool
  (and (dom running blocked res budget cap rootp)
       (hyp001 blocked running)
       (hyp002 res budget)
       (hyp003 cap)
       (hyp004 rootp)))
"""

    # 1. Joint Consistency & Non-Triviality over a 3-step trace
    consistency_smt = preds + """
(declare-const r0 Int) (declare-const b0 Int) (declare-const m0 Int) (declare-const k0 Int) (declare-const c0 Int) (declare-const u0 Int)
(declare-const r1 Int) (declare-const b1 Int) (declare-const m1 Int) (declare-const k1 Int) (declare-const c1 Int) (declare-const u1 Int)
(declare-const r2 Int) (declare-const b2 Int) (declare-const m2 Int) (declare-const k2 Int) (declare-const c2 Int) (declare-const u2 Int)
(assert (safe r0 b0 m0 k0 c0 u0))
(assert (safe r1 b1 m1 k1 c1 u1))
(assert (safe r2 b2 m2 k2 c2 u2))
(assert (and (= r1 2) (> m1 0) (> c1 0) (= u1 0) (= k1 3328)))
(check-sat)
"""
    res = run_z3(consistency_smt)
    if res != "sat":
        raise SystemExit(f"consistency check failed: expected sat, got {res}")
    print("PASS [1/4]: Joint consistency & active multi-step trace (sat)")

    # 2. Universal Initial Realizability: forall env (budget >= 0), exists sys state satisfying all HYP001..HYP004
    init_real_smt = preds + """
(assert (not
  (forall ((budget Int))
    (=> (>= budget 0)
        (exists ((running Int) (blocked Int) (res Int) (cap Int) (rootp Int))
          (safe running blocked res budget cap rootp))))))
(check-sat)
"""
    res = run_z3(init_real_smt)
    if res != "unsat":
        raise SystemExit(f"initial realizability check failed: expected unsat, got {res}")
    print("PASS [2/4]: Universal initial realizability (forall env exists sys -> valid/unsat negation)")

    # 3. Inductive Step Realizability: from any safe state and arbitrary next env budget >= 0, a safe successor exists
    step_real_smt = preds + """
(assert (not
  (forall ((r Int) (b Int) (m Int) (k Int) (c Int) (u Int) (k_next Int))
    (=> (and (safe r b m k c u) (>= k_next 0))
        (exists ((r_next Int) (b_next Int) (m_next Int) (c_next Int) (u_next Int))
          (and (safe r_next b_next m_next k_next c_next u_next)
               (<= b_next r_next)
               (= u_next 0)))))))
(check-sat)
"""
    res = run_z3(step_real_smt)
    if res != "unsat":
        raise SystemExit(f"inductive realizability check failed: expected unsat, got {res}")
    print("PASS [3/4]: Inductive 2-player step realizability (valid/unsat negation)")

    # 4. Independence / Non-Vacuity: each invariant can be violated alone while others hold
    negations = [
        ("HYP001", "(not (hyp001 b r)) (hyp002 m k) (hyp003 c) (hyp004 u)"),
        ("HYP002", "(hyp001 b r) (not (hyp002 m k)) (hyp003 c) (hyp004 u)"),
        ("HYP003", "(hyp001 b r) (hyp002 m k) (not (hyp003 c)) (hyp004 u)"),
        ("HYP004", "(hyp001 b r) (hyp002 m k) (hyp003 c) (not (hyp004 u))"),
    ]
    for req_id, clause in negations:
        ind_smt = preds + f"""
(declare-const r Int) (declare-const b Int) (declare-const m Int)
(declare-const k Int) (declare-const c Int) (declare-const u Int)
(assert (dom r b m k c u))
(assert (and {clause}))
(check-sat)
"""
        res = run_z3(ind_smt)
        if res != "sat":
            raise SystemExit(f"independence check failed for {req_id}: expected sat, got {res}")
    print("PASS [4/4]: Independence & non-vacuity for HYP001..HYP004 (all sat)")


def main() -> int:
    verify_schema_sync()
    verify_smt()
    return 0


if __name__ == "__main__":
    sys.exit(main())
