import { FormSchema, RadioGroupComponentProps } from '../types'
import { ElRadio } from 'element-plus'

export const useRenderRadio = () => {
  const renderRadioOptions = (item: FormSchema) => {
    // 如果有别名，就取别名
    const componentProps = item?.componentProps as RadioGroupComponentProps
    const valueAlias = componentProps?.props?.value || 'value'
    const labelAlias = componentProps?.props?.label || 'label'
    const disabledAlias = componentProps?.props?.disabled || 'disabled'
    return componentProps?.options?.map((option) => {
      const { ...other } = option
      return (
        <ElRadio
          {...other}
          disabled={option[disabledAlias || 'disabled']}
          label={option[labelAlias || 'label']}
          value={option[valueAlias || 'value']}
        />
      )
    })
  }

  return {
    renderRadioOptions
  }
}
