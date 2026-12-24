/**
 * @file f2mc_hw.h
 * @brief 目标接口硬件引脚/阈值统一定义（F3~F5 共享）
 */
#ifndef F2MC_HW_H
#define F2MC_HW_H

#include "drv_pin.h"

/**
 * @name 目标 DBG 单线（分脚结构：PB14 经 22Ω 到 DBG 端子，PB14 经 220Ω 到 PB12）
 * @warning 本板 F2MC 使用受控 5V；5V 时目标 VIH≈3.5V > PB14 推挽高 3.3V，
 *   故 TX 一律开漏（STM32F1 原生 OD 模式）：发 1=释放（目标侧 2.2k 上拉），
 *   发 0=输出低；空闲=输入。PB12/PB14 为 FT 脚，输入可直收 5V。
 * @{ */
#define DBG_TX_PIN          DRV_PIN('B', 14)  /**< PB14 → DBG（TX，开漏） */
#define DBG_RX_PIN          DRV_PIN('B', 12)  /**< PB12 ← DBG（RX，EXTI 下降沿） */
#define SWCLK_PIN           DRV_PIN('B', 13)  /**< PB13 SWCLK，恒输入（防误短接互顶） */
/** @} */

/**
 * @name 目标 VCC 检测（F2MC-LINK v1.1/v1.2：PB0 = ADC1_IN8；v1.0 为 PA0/IN0——PA0 被原设计 WKUP 占用。
 *       4.7k:4.7k 分压 → 引脚电压 = VCC/2，采样点在电源开关之后）
 * @{ */
#define VCC_DIVIDER_NUM     2U      /**< 分压比（VCC = 引脚电压 × 2） */
#define VCC_NORMAL_MV       4500U   /**< 以下为轻微压降 */
#define VCC_ON_MV           4200U   /**< 以下为欠压警告 */
#define VCC_SEVERE_MV       3800U   /**< 以下为严重欠压，擦写需单条授权 */
#define VCC_HARD_MIN_MV     3500U   /**< 供电硬下限，不是 MCU 最低写压 */
#define VCC_MAX_MV          5500U   /**< 仅限允许 5V 编程的目标 */
#define VCC_OFF_MV          500U    /**< ≤0.5V 视为目标已断电 */

/** @name 目标电源开关（F2MC-LINK v1.2：PA8=PWR_EN → T2 SI2302 → T1 SI2309）
 * @{ */
#define PWR_EN_PIN          DRV_PIN('A', 8)   /**< 高有效；默认低=目标不上电 */
/** @} */
/** @} */

#endif /* F2MC_HW_H */
