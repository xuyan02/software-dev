检查全部已暂存改动。需要修改的问题写成 `arche comment add <qname> -`（评论正文从 stdin 读，见下），
`passed=false` 的每个对象都列进 `sections`。

输入有界，覆盖范围必须自己说清：

1. 先用 `arche status --porcelain --detail` 统计本轮暂存改动的规模（文件数、对象数），
   再按 `arche diff` 的每个对象逐个核对；不要试图一次读完整个设计空间。
2. `shell` 的单次输出上限是 64 KiB，超出会被静默截断（尾部是 `[output truncated]`）。
   需要读长内容时先落盘再分段读：
   `arche show <qname> --format md > /tmp/summary-object.md`，
   `wc -l /tmp/summary-object.md`，再用 `sed -n 'a,bp' /tmp/summary-object.md` 逐段读完。
3. 只有在本轮暂存改动全部被覆盖时才回答 `passed:true`。读不完（输出被截断、命令失败、
   对象数超过你能核对的范围）时不要报通过：把未覆盖的对象写进 `sections`、
   `passed:false`，并在 `arche comment add <qname> -` 里写明「本轮未能覆盖」。
4. 写评论正文时不要把它拼进单引号参数（正文里的 `'` 会截断命令）。用带引号的 heredoc 走 stdin：

   ```bash
   arche comment add <qname> - <<'EOF'
   这里可以自由写正文，包括单引号 ' 与反引号 `。
   EOF
   ```

输出 JSON：{"passed":true|false,"files":[{"path":"...","sections":["<qname>", ...]}],"directories":[{"path":"...","sections":["<qname>", ...]}]}
只返回这个 JSON 对象。
