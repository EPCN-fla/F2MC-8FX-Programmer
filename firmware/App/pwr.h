/** @file pwr.h  PA8=PWR_EN；PB0=ADC1_IN8（开关后 4.7k:4.7k 分压）。 */
#ifndef PWR_H
#define PWR_H
#include <stdint.h>
#include <rtthread.h>

void     pwr_init(void);
/** USB ISR：配置生效/挂起/撤销。恢复授权不会自动重启目标。 */
void     pwr_usb_budget(rt_bool_t allowed);
/** f2mc_task 每条命令前消费一次掉电事件。 */
rt_bool_t pwr_take_loss(void);
#define PWR_ADC_ERROR UINT32_MAX
/** 返回目标 mV 或 PWR_ADC_ERROR（不代表断电）。 */
uint32_t pwr_vcc_mv(void);
typedef enum {
    PWR_OFF = 0, PWR_NORMAL = 1, PWR_DROP = 2, PWR_WARNING = 3,
    PWR_SEVERE = 4, PWR_TOO_LOW = 5, PWR_TOO_HIGH = 6, PWR_ADC_FAULT = 7
} pwr_grade_t;

/* 生命周期限于单条 L1 命令。发出任意 L2 帧后都不再允许返回可重试的确认请求。 */
typedef struct {
    rt_bool_t authorized;
    rt_bool_t started;
    uint16_t mv;
} pwr_write_t;

pwr_grade_t pwr_grade(uint32_t mv);
void pwr_clear_erase_range(void);
void pwr_erase_range(uint16_t *min_mv, uint16_t *max_mv);
/** 以下接口返回 L1 状态码；检查电压本身不改变供电。 */
uint8_t pwr_check_write(pwr_write_t *op);
uint8_t pwr_check(void);
uint8_t pwr_switch(rt_bool_t on);  /* 开：3s 内上升且稳定，否则自动关断 */
uint8_t pwr_discharge(void);       /* 关：10s 内连续 ≤500mV 至少 300ms */
/** start 成功后须调用 stop，期间禁止其他 ADC 操作。 */
uint8_t pwr_monitor_start(pwr_write_t *op);
void    pwr_monitor_sample(void);
uint8_t pwr_monitor_stop(pwr_write_t *op);
#endif /* PWR_H */
