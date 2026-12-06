# Code-optimization pass.
#
# A project trigger creates one of these tasks. The task fans out into four
# full-repository reviews. Each child is an independent review task so the four
# levels can run concurrently.

workflow code_optimization {
  title "Code optimization"
  initial dispatch

  stage dispatch {
    created {
      set_state in_progress
      create_child code_review_l1_full "L1 全仓检查"
      create_child code_review_l2_full "L2 全仓检查"
      create_child code_review_l3_full "L3 全仓检查"
      create_child code_review_l4_full "L4 全仓检查"
    }

    action true {
      enter("waiting")
    }
  }

  stage waiting {
    wait_for_children {
      local failed = count_failed_children("code_review_l1_full")
        + count_failed_children("code_review_l2_full")
        + count_failed_children("code_review_l3_full")
        + count_failed_children("code_review_l4_full")
      local abandoned = count_abandoned_children("code_review_l1_full")
        + count_abandoned_children("code_review_l2_full")
        + count_abandoned_children("code_review_l3_full")
        + count_abandoned_children("code_review_l4_full")

      if failed > 0 or abandoned > 0 then
        vars.result = "failed"
      else
        vars.result = "completed"
      end
      enter("ended")
    }
  }
}
