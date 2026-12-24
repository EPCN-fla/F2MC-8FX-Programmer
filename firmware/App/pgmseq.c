/** @file pgmseq.c  New8FX Serial PGM §5.2：VCC 上升前 DBG 必须为低。 */
#include "pgmseq.h"
#include "f2mc_hw.h"
#include "pwr.h"
#include "vendor.h"
#include "cmd.h"
#include "rtt_log.h"

#define DBG_HOLD_MS 1200U

/* 无论初始残压多少，都要关断 PA8 并确认放电。先预置 ODR，避免从
 * wire 的释放态切到推挽高，给断电目标瞬间倒灌。R19 同时提供泄放路径。 */
static uint8_t cold_start(rt_bool_t program)
{
    uint8_t st;
    rt_pin_write(DBG_TX_PIN, PIN_LOW);
    rt_pin_mode(DBG_TX_PIN, PIN_MODE_OUTPUT_OD);
    st = pwr_discharge();
    if (!program)
        rt_pin_mode(DBG_TX_PIN, PIN_MODE_INPUT); /* 运行用户程序：上电前释放 */
    if (st == L1_ST_OK)
        st = pwr_switch(RT_TRUE);
    if (program && st == L1_ST_OK)
    {
        /* 不能仅在上升沿判断供电：保持期间也须处在 5V 窗口。 */
        rt_tick_t start = rt_tick_get();
        do
        {
            rt_thread_mdelay(50);
            st = cmd_abort_pending() ? L1_ST_ABORTED : pwr_check();
        } while (st == L1_ST_OK && rt_tick_get() - start < rt_tick_from_millisecond(DBG_HOLD_MS));
    }
    if (st != L1_ST_OK)
        (void)pwr_switch(RT_FALSE);
    rt_pin_mode(DBG_TX_PIN, PIN_MODE_INPUT);
    return st;
}

uint8_t pgmseq_enter(void)
{
    LOGI("pgmseq: cold entry\n");
    return cold_start(RT_TRUE);
}

uint8_t pgmseq_power_cycle_run(void)
{
    LOGI("pgmseq: cold run\n");
    return cold_start(RT_FALSE);
}
