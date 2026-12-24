/** @file pwr.c  PA8 高有效电源开关，PB0 采样开关后的 5V_OUT。 */
#include "pwr.h"
#include "f2mc_hw.h"
#include "vendor.h"
#include "cmd.h"
#include "rtt_log.h"
#include "adc.h"

#define ADC_VREF_MV         3300U
#define ADC_FULL_SCALE      4095U
#define ADC_CONV_TIMEOUT_MS 10U
#define VCC_POLL_MS         50U
#define PWR_RISE_TIMEOUT_MS 3000U
#define DISCHARGE_TIMEOUT_MS 10000U
#define DISCHARGE_DWELL_MS  300U

static rt_bool_t calibrated;
static volatile rt_bool_t usb_allowed;
static volatile rt_bool_t power_lost;

void pwr_usb_budget(rt_bool_t allowed)
{
    usb_allowed = allowed;
    if (!allowed)
    {
        rt_pin_write(PWR_EN_PIN, PIN_LOW);
        power_lost = RT_TRUE;
        cmd_request_abort();
    }
}

rt_bool_t pwr_take_loss(void)
{
    if (!power_lost) return RT_FALSE;
    power_lost = RT_FALSE;
    pwr_clear_erase_range();
    return RT_TRUE;
}

void pwr_init(void)
{
    rt_pin_write(PWR_EN_PIN, PIN_LOW);
    rt_pin_mode(PWR_EN_PIN, PIN_MODE_OUTPUT);
    calibrated = (HAL_ADCEx_Calibration_Start(&hadc1) == HAL_OK);
    if (!calibrated)
        LOGE("ADC calibration failed\n");
}

static uint32_t to_mv(uint32_t raw)
{
    return raw * ADC_VREF_MV * VCC_DIVIDER_NUM / ADC_FULL_SCALE;
}

/* ADC1_IN8 配置为连续转换；首个样本须确认转换成功，失败不能当作 0V。 */
static rt_bool_t start_adc(void)
{
    if (!calibrated || HAL_ADC_Start(&hadc1) != HAL_OK ||
        HAL_ADC_PollForConversion(&hadc1, ADC_CONV_TIMEOUT_MS) != HAL_OK)
    {
        (void)HAL_ADC_Stop(&hadc1);
        LOGE("VCC ADC unavailable\n");
        return RT_FALSE;
    }
    return RT_TRUE;
}

uint32_t pwr_vcc_mv(void)
{
    if (!start_adc())
        return PWR_ADC_ERROR;
    uint32_t mv = to_mv(HAL_ADC_GetValue(&hadc1));
    return HAL_ADC_Stop(&hadc1) == HAL_OK ? mv : PWR_ADC_ERROR;
}

pwr_grade_t pwr_grade(uint32_t mv)
{
    if (mv == PWR_ADC_ERROR) return PWR_ADC_FAULT;
    if (mv <= VCC_OFF_MV) return PWR_OFF;
    if (mv < VCC_HARD_MIN_MV) return PWR_TOO_LOW;
    if (mv < VCC_SEVERE_MV) return PWR_SEVERE;
    if (mv < VCC_ON_MV) return PWR_WARNING;
    if (mv < VCC_NORMAL_MV) return PWR_DROP;
    return mv <= VCC_MAX_MV ? PWR_NORMAL : PWR_TOO_HIGH;
}

static rt_bool_t valid(uint32_t mv)
{
    return mv >= VCC_HARD_MIN_MV && mv <= VCC_MAX_MV;
}

static uint8_t write_voltage(pwr_write_t *op, uint32_t mv)
{
    if (!valid(mv) || (mv < VCC_SEVERE_MV && op->started && !op->authorized))
    {
        LOGE("erase/write power fault: %lu mV, started=%u\n", (unsigned long)mv, (unsigned)op->started);
        return L1_ST_PWR_FAULT;
    }
    if (mv >= VCC_SEVERE_MV || op->authorized) return L1_ST_OK;
    LOGW("erase/write needs confirmation: %lu mV\n", (unsigned long)mv);
    op->mv = (uint16_t)mv;
    return L1_ST_PWR_CONFIRM;
}

uint8_t pwr_check_write(pwr_write_t *op)
{
    return write_voltage(op, pwr_vcc_mv());
}

uint8_t pwr_check(void)
{
    uint32_t mv = pwr_vcc_mv();
    if (valid(mv))
        return L1_ST_OK;
    LOGE("5V_OUT invalid: %lu mV\n", (unsigned long)mv);
    return L1_ST_PWR_FAULT;
}

/* 断电必须连续达标，残压反弹重新计时。包含保持期在内总计不超过 10s。 */
uint8_t pwr_discharge(void)
{
    rt_tick_t deadline = rt_tick_get() + rt_tick_from_millisecond(DISCHARGE_TIMEOUT_MS);
    rt_tick_t since = 0;
    rt_bool_t low = RT_FALSE;
    (void)pwr_switch(RT_FALSE);
    for (;;)
    {
        uint32_t mv = pwr_vcc_mv();
        rt_tick_t now = rt_tick_get();
        if (cmd_abort_pending())
            return L1_ST_ABORTED;
        if (mv == PWR_ADC_ERROR)
            return L1_ST_PWR_FAULT;
        if (mv > VCC_OFF_MV)
            low = RT_FALSE;
        else if (!low)
        {
            since = now;
            low = RT_TRUE;
        }
        else if (now - since >= rt_tick_from_millisecond(DISCHARGE_DWELL_MS))
            return L1_ST_OK;
        if ((rt_int32_t)(now - deadline) >= 0)
        {
            LOGE("discharge timeout: %lu mV, check backfeed\n", (unsigned long)mv);
            return L1_ST_TIMEOUT;
        }
        rt_thread_mdelay(VCC_POLL_MS);
    }
}

uint8_t pwr_switch(rt_bool_t on)
{
    rt_tick_t deadline = rt_tick_get() + rt_tick_from_millisecond(PWR_RISE_TIMEOUT_MS);
    uint32_t prev = 0U, stable = 0U;
    if (!on || cmd_abort_pending())
    {
        rt_pin_write(PWR_EN_PIN, PIN_LOW);
        return on ? L1_ST_ABORTED : L1_ST_OK;
    }
    if (!usb_allowed) return L1_ST_PWR_FAULT;
    rt_pin_write(PWR_EN_PIN, PIN_HIGH);
    /* 捕获检查和置位之间的挂起中断，避免已失去授权仍然导通。 */
    if (!usb_allowed || power_lost)
    {
        rt_pin_write(PWR_EN_PIN, PIN_LOW);
        return L1_ST_PWR_FAULT;
    }
    for (;;)
    {
        uint32_t mv = pwr_vcc_mv();
        uint32_t delta = mv > prev ? mv - prev : prev - mv;
        if (cmd_abort_pending() || mv > VCC_MAX_MV ||
            (rt_int32_t)(rt_tick_get() - deadline) >= 0)
        {
            rt_pin_write(PWR_EN_PIN, PIN_LOW);
            LOGE("power up stopped: %lu mV\n", (unsigned long)mv);
            return cmd_abort_pending() ? L1_ST_ABORTED : L1_ST_PWR_FAULT;
        }
        stable = valid(mv) && valid(prev) && delta < 100U ? stable + 1U : 0U;
        if (stable >= 3U)
        {
            LOGI("5V_OUT stable: %lu mV\n", (unsigned long)mv);
            return L1_ST_OK;
        }
        prev = mv;
        rt_thread_mdelay(VCC_POLL_MS);
    }
}

/* 仅 f2mc_task 使用 ADC。擦除等待期间只读 DR，不能阻塞或打印而错过 ACK。 */
static uint32_t min_raw, max_raw;

/* 仅保存真正发出擦除末帧的采样，跨目标复位保留，USB 掉电由任务清理。 */
static uint16_t erase_min_mv, erase_max_mv;

void pwr_clear_erase_range(void)
{
    erase_min_mv = erase_max_mv = 0U;
}

void pwr_erase_range(uint16_t *min_mv, uint16_t *max_mv)
{
    *min_mv = erase_min_mv;
    *max_mv = erase_max_mv;
}

uint8_t pwr_monitor_start(pwr_write_t *op)
{
    if (!start_adc())
        return L1_ST_PWR_FAULT;
    min_raw = max_raw = HAL_ADC_GetValue(&hadc1);
    uint8_t st = write_voltage(op, to_mv(min_raw));
    if (st == L1_ST_OK && cmd_abort_pending()) st = L1_ST_ABORTED;
    if (st != L1_ST_OK && HAL_ADC_Stop(&hadc1) != HAL_OK)
        return L1_ST_PWR_FAULT;
    return st;
}

void pwr_monitor_sample(void)
{
    uint32_t raw = hadc1.Instance->DR;
    if (raw < min_raw) min_raw = raw;
    if (raw > max_raw) max_raw = raw;
}

uint8_t pwr_monitor_stop(pwr_write_t *op)
{
    pwr_monitor_sample();
    HAL_StatusTypeDef rc = HAL_ADC_Stop(&hadc1);
    erase_min_mv = (uint16_t)to_mv(min_raw);
    erase_max_mv = (uint16_t)to_mv(max_raw);
    LOGI("erase 5V_OUT min=%lu max=%lu mV\n",
         (unsigned long)erase_min_mv, (unsigned long)erase_max_mv);
    if (rc != HAL_OK || !valid(erase_max_mv)) return L1_ST_PWR_FAULT;
    return write_voltage(op, erase_min_mv);
}
