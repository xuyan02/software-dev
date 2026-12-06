# Project root workflow.
#
# It creates the two long-lived project workers:
#   - triage: inspects the triage pool and moves work to the development pool.
#   - development_iteration: plans development rounds and verifies their
#     development tasks.
#
# The code-optimization pass is a project trigger, not a child of the root.

workflow software_development {
  title "Software development"
  initial running

  stage running {
    created {
      set_state in_progress
      create_child triage "分诊"
      create_child development_iteration "开发迭代"
    }
  }
}
