# Long-lived issue triage.
#
# The triage agent inspects the triage pool, performs the first analysis, and
# currently has one disposition: move the Issue to the development pool.

workflow triage {
  title "Issue triage"
  initial triage

  role classifier agent triage

  var done: bool "本轮分诊完成"
  var wake: bool "收到 Issue 事件"

  stage triage {
    active classifier

    operation done
      "本轮分诊完成"
      "当前待分诊 Issue 已处理完。"
      by classifier
    {
      vars.done = true
    }

    action vars.done == true {
      vars.done = false
      enter("waiting")
    }
  }

  stage waiting {
    active classifier

    operation issue_arrived
      "收到 Issue 事件"
      "有新的 Issue 或 Issue 更新，开始分诊。"
      by classifier
    {
      vars.wake = true
    }

    action vars.wake == true {
      vars.wake = false
      enter("triage")
    }
  }
}
