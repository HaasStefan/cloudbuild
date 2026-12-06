# Resources and priority

Independent ready actions are ordered by descending `priority`, then run concurrently
within global CPU and memory budgets.

```json
{
  "priority": 100,
  "resources": {
    "cpu_weight": 4,
    "memory_budget_mb": 8192,
    "max_peak_memory_mb": 12288
  }
}
```

## Scheduler controls

| Field | Meaning |
| --- | --- |
| `priority` | Higher values are admitted first at each graph level |
| `cpu_weight` | Weighted units reserved from `--jobs` |
| `memory_budget_mb` | MiB reserved from the global memory budget |
| `max_peak_memory_mb` | Observed process-group RSS limit for this action |

Set the invocation-wide memory budget in MiB:

```sh
cloudbuild build --jobs 24 --memory-budget-mb 32768
```

A target that requests more CPU or memory than the global budget produces an
explicit configuration error before it can start. If no memory budget is supplied,
reservation is unbounded but per-action peak limits still apply.

Peak memory covers the process group, including spawned compilers and tool children.
CloudBuild samples resident memory and kills the complete group when a configured
limit is crossed. The action summary includes the observed peak in MiB.

Weights allow a useful action to consume several scheduler slots. For example, one
link action with `cpu_weight: 8` will not start alongside as many independent tasks
as an ordinary weight-one transpiler.
