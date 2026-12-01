本角色由确定性运行时执行：读取本任务的 Git MR，调用 Foundry 的合入接口把代码合入目标分支，
然后发送 `merge:merged` 或 `merge:failed`。不调用 LLM。
