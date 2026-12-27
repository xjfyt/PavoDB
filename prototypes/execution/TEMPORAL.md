# 时态查询值和跨语言回导

> **对应代码** — [时态求值](src/expr/temporal.rs) · [输入与规范化](src/expr/temporal/iso.rs) · [会话回归](../../crates/pavodb/tests/temporal.rs)
> **维护提示** — 更改时区数据、类型标记、精度、输入格式或存储能力时同步复核
> **最后验证** — 2026-12-27

## 一、显式启用

本能力限查询值，不增加持久化字段类型。默认构建不含时态依赖。通过应用包或运行器启用同名 `temporal` 特性，绑定和执行一起生效。只启用底层内部 crate 不能作为应用接入方式。

```bash
cargo test --locked -p pavodb --test temporal
cargo test --locked -p pavodb --no-default-features --features temporal --test temporal
cargo build --locked -p pavodb-runner --features temporal
```

锁定 [Jiff 1.1.1](https://docs.rs/jiff/1.1.1/jiff/) 的 `std` 和 `tzdb-bundle-always`，显式使用内置时区库。当前 `jiff-core` 为 1.1.1，`jiff-tzdb` 为 1.0.0，内置 IANA 数据版本 2026f。三个包的最低 Rust 版本均为 1.85，许可证均允许选 MIT。更换时区数据后需重验历史偏移和未来夏令时。语法范围参照[时态函数](https://neo4j.com/docs/cypher-manual/current/functions/temporal/)及[固定 M23 语料](../../tools/conformance/TCK.md)，不承诺完整方言互通。

## 二、类型和边界

支持 `date`、`localtime`、`time`、`localdatetime`、`datetime` 的显式构造。NULL 输入返回 NULL。日历为公历，年份 0000 至 9999，支持年月日、周历和年内序号。省略月、日时从对应时段首日开始。时刻精确到纳秒，超过九位小数或闰秒拒绝。日期与时刻用大写 `T` 分隔，省略时刻视作午夜。

- `date`、`localtime` 和 `localdatetime` 不接受带时区的字符串。通过 `date(d)` 或 `localtime(d)` 从显式时态值抽取当地成分。
- `time` 和 `datetime` 省略时区时取 UTC，显式偏移范围为 ±18 小时。仅 `datetime` 接受方括号内的 IANA 名称。夏令时缺口直接拒绝。重叠时间必须加偏移，偏移与时区规则冲突时也拒绝。
- 同类型带偏移的值先按对应时刻比较，再按偏移和区域名区分。无偏移的值按当地时间比较。与普通字符串不等，跨类型范围比较为 NULL。

```cypher
WITH datetime('2024-11-03T01:30-04:00[America/New_York]') AS a,
     datetime('2024-11-03T01:30-05:00[America/New_York]') AS b
RETURN a < b, b.epochSeconds - a.epochSeconds, a.timezone;
```

此例返回真、3600 和 `America/New_York`。可读日期的 `year`、`quarter`、`month`、`day`、`weekYear`、`week`、`weekDay`、`ordinalDay`、`dayOfQuarter`，时刻的 `hour`、`minute`、`second`、`millisecond`、`microsecond`、`nanosecond`，带偏移的 `timezone`、`offset`、`offsetSeconds`、`offsetMinutes`，以及 `datetime` 的 `epochSeconds`、`epochMillis`。未知或不适用字段报错。

## 三、字段构造和时间戳

`date`、`localtime`、`time`、`localdatetime`、`datetime` 可接收字段映射。日期从 `year` 起，选月日、周和周内日、年内日、季度和季内日四组之一。字段从大到小不得跳级，缺少末尾的日历成分取首日，时分秒取零。拒绝未知字段、冲突及溢出。亚秒按给出的精度分段，例如 `{millisecond:7,microsecond:8,nanosecond:9}` 等于 7008009 纳秒。

```cypher
WITH date({year:2024,week:9,dayOfWeek:4}) AS day,
     localtime({hour:15,minute:30}) AS clock
RETURN datetime({date:day,time:clock,timezone:'Asia/Shanghai'});
```

可以从 `date` 和 `time` 分别选择日期与时刻，或用 `datetime` 选择二者，再覆盖指定成分。有偏移的来源转换到新时区时先换算相同时刻，无偏移的来源保留当地时间。仅时刻且无日期时，时区参数只接受固定偏移。将区域时间抽取为 `time` 时只保留当时偏移。

`datetime.fromEpoch(seconds,nanoseconds)` 和 `datetime.fromEpochMillis(milliseconds)` 使用 UTC，纳秒参数限定 0 至 999999999。负时间戳读取秒或毫秒时向下取整。例如 1970 年前一纳秒的两个字段都为 -1。

## 四、按单位截断

五种类型都接受 `类型.truncate(单位,时态值[,覆盖字段])`。日历截断支持 `millennium`、`century`、`decade`、`year`、`weekYear`、`quarter`、`month`、`week`、`day`，时刻支持 `day`、`hour`、`minute`、`second`、`millisecond`、`microsecond`。按当地时间截断到单位起点，周从周一开始，周历年从第一周周一开始。

可追加字段覆盖结果。时区覆盖保留截断后的当地时间，区域偏移按新日期重算。毫秒和微秒截断后保留高位，较小单位从零开始。例如 `localtime.truncate('microsecond',localtime('12:13:14.123456789'),{nanosecond:2})` 得到 `12:13:14.123456002`。

## 五、持续时间

负号可以出现在各个分量前。例如 `PT-1H-1M-1S` 的秒数为 -3661，`P-1DT-1H-1M` 的日数为 -1、秒数为 -3660。这些值也能从日期差结果转成字符串后重新读入。扩展格式的第一个连字符前必须是四位年份。

`duration` 分别保存整月、日和纳秒精度的经过时间。三者不能相互抵消，例如 `P1D` 与 `PT24H` 不相等。可接受 ISO 期间文本、扩展形式 `P0002-03-04T05:06:07.000000008` 及包含 `years`、`months`、`weeks`、`days`、`hours`、`minutes`、`seconds`、`milliseconds`、`microseconds`、`nanoseconds` 的非空映射。单位大小写重复、数字越界或不足一纳秒的精度均拒绝。

按固定十进制拆分小数，仅小数月折算时按公历年平均 365.2425 天除以 12，日的小数部分按一天 86400 秒拆分。ISO 文本只有最后一项可带小数。以 `PT-0.001S` 为例，`seconds` 为 -1，`nanosecondsOfSecond` 为 999000000。整月、整日、整秒和读取的整数分量均不得超过 INT64。按秒数合并超大期间时同样拒绝溢出。

不同期间的大小比较返回 NULL，`ORDER BY` 按上述平均月长度给出稳定次序，并用月、日和经过时间打破平局。见[持续时间回归](../../crates/pavodb/tests/duration.rs)及[参考探针](../../tools/conformance/k0_cases.py)的 `duration` 组。

## 六、日期与时刻之差

`duration.between(a,b)` 从起点时区计算完整月和日，剩余部分按时刻差计至纳秒。`duration.inMonths` 与 `duration.inDays` 分别只取完整月和日，`duration.inSeconds` 使用实际经过的时间。比较两端时，缺失的日期或时区取自另一端，缺失的时刻取午夜。只有时刻而两端都没有日期时不能单独计算月差或日差。

两端都没有时区时，直接按公历日期及本地时刻求差，覆盖年份 0000 到 9999 的最后一纳秒。例如，`duration.between(date('9999-12-31'), date('9999-12-31'))` 返回 `PT0S`。从 0000 年 1 月 1 日到 9999 年 12 月 31 日相隔 3,652,424 天。以纳秒等单位读取期间的分量时，仍须遵守整数范围。

只有一端含日期时，月差和日差直接返回零。其余涉及带时区值的求差要求补齐后的端点能转换为时区库支持的时间戳。日历步进中遇夏令时缺口时向前跨过缺口，遇重叠时优先保留原偏移。直接构造当地时间时仍需显式消除歧义。举例而言，纽约 2024 年 3 月 9 日中午至次日中午，`between` 为 `P1D`，`inSeconds` 为 `PT23H`。

## 七、JSON 传输

输出保留类型和规范 ISO 文本。未指定区域名时不从宿主补充。秒及小数为零时只显示时分，亚秒去除结尾零，零偏移显示 `Z`。

```json
{"_pavoTemporal":"datetime","iso":"2024-07-01T12:00:00.000000001+02:00[Europe/Stockholm]"}
```

回导端按已知类型选择固定构造器，以参数传入 `iso` 文本。例如 `RETURN datetime($iso)`。不要将类型名拼进查询或让客户端时间库先降到毫秒。启用特性后，参数和映射字面量中的 `_pavoTemporal` 均保留给执行器使用，直接传入上述对象会在绑定时拒绝。写入普通文本列前须显式使用 `toString`，另行保存类型。

## 八、语句和事务时刻

只在启用 `temporal` 的构建中提供以下时钟。五个日期和时刻构造器均可使用。无时区参数时使用 UTC，显式指定时使用固定偏移或随包时区库。不会读取宿主时区设置。

| 调用 | 取值时机 |
|------|----------|
| `datetime()`、`datetime.statement()` | 每次语句开始时取值，所有行、子查询及 UNION 分支共用 |
| `datetime.transaction()` | 显式读写事务开始后固定，直到提交或回滚。无显式事务时与语句时刻相同 |
| `datetime.realtime()` | 每次实际调用时读取系统时钟 |
| `timestamp()` | 语句时刻的 Unix 毫秒值，与 `datetime().epochMillis` 相同 |

三个带后缀的调用可传单个时区名或偏移字符串，传 NULL 返回 NULL。只含 `timezone` 的构造映射等同于显式语句时钟。先把相同绝对时刻换算成指定区域的当地时间，再按所选类型提取成分。区域夏令时重叠时保留实际偏移。

```cypher
RETURN datetime.transaction('Europe/Paris') AS started,
       datetime.statement('+05:45') AS current,
       localtime({timezone:'Asia/Tokyo'}) AS local,
       timestamp() AS milliseconds;
```

系统时钟可能重复或回拨。值的存储精度可达纳秒，不保证系统每纳秒更新。Windows 回归用能精确表示的 100 纳秒整倍数检查重叠时间的偏移与回导。应用复用预算或预编译计划时会重新确定语句时间，剩余工作量、内存额度和取消状态保留。见[会话回归](../../crates/pavodb/tests/clocks.rs)、[时刻快照](../contracts/src/clock.rs)。
