# Held-out trial

Twelve new coding tasks on pinned repositories. Six multi-defect repairs,
three nontrivial extractions, two cross-file migrations and a feature. Each
task gets three independently initialized gpt-6.3-astra agents at medium
effort, one per arm. Every arm has unrestricted offline shell tools for the
task, including compilers and scripts, 18 rounds and a hard budget of 3,200
o200k_base tokens covering commands, displayed outputs and incremental guides.
Budget set between the earlier 2,000 stress and 4,000 observational thresholds
to leave room for harder edits. Final answer, shared prompt, budget meter,
internal model usage and overhead excluded. Order randomized. No forced calls.
Incumbent gets an optional CLI guide for master. Candidate gets an optional
guide for the new build. Shell gets neither. Optional conditions measure the
policy including the guide, regardless of actual adoption. Track all attempts.
Start with matching tree IDs. Score only if submitted, file scope passes and
all hidden checks pass, no partial credit. Record every failure and any
harness repairs. No repeat selection. Compare candidate vs shell first, vs
incumbent separately. Two-sided sign test on discordant pairs, descriptive
only. Report text, actions, time within commands, and exact passes. General
superiority would need more solves spanning multiple task families, no family
worse and p < .05 vs shell. Repeated repositories, deliberately designed
faults and a tight budget limit generalization. Supplemental project checks do
not change the primary score.
